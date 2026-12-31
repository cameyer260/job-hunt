//! Polite company-website crawl: homepage + about/team/company/careers/blog (≤ 6 pages total).
//!
//! Extracts visible text (no script/style/noscript), LinkedIn / X / GitHub links, company-domain
//! emails, a product summary, and founder / engineering-lead contacts — heuristically, and via the
//! tool-free AI extractor when a runner is supplied. AI-extracted contacts are cross-checked
//! against the fetched text so hallucinated people/links never get through.

use crate::ai::prompts::{build_team_extract_prompt_for, TeamExtractResponse};
use crate::ai::{run_json_with_retry, truncate_chars, LlmRequest, LlmRunner, TaskKind};
use crate::config::AiStageConfig;
use crate::contacts::github_email::org_from_url;
use crate::contacts::{
    classify_title, domain_from_website, email_matches_domain, is_generic_mailbox,
    is_noreply_mailbox, is_person_linkedin, merge_candidate, name_tokens, normalize_linkedin_url,
    normalize_x_url, RoleClass,
};
use crate::http::HttpClient;
use crate::models::ContactCandidate;
use anyhow::{anyhow, Result};
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

#[derive(Debug, Clone, Default)]
pub struct SiteCrawlResult {
    pub product_summary: String,
    pub contacts: Vec<ContactCandidate>,
    pub linkedin_urls: Vec<String>,
    pub x_urls: Vec<String>,
    pub github_org: Option<String>,
    pub emails: Vec<String>,
    pub raw_excerpt: String,
    /// Final URLs of pages that were fetched and parsed.
    pub pages_fetched: Vec<String>,
    /// Non-fatal problems (homepage unreachable, AI extraction failed, …).
    pub warnings: Vec<String>,
}

pub const MAX_PAGES: usize = 6;
const PAGE_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const EXCERPT_PER_PAGE_CHARS: usize = 2_000;
const EXCERPT_TOTAL_CHARS: usize = 6_000;
const LLM_PER_PAGE_CHARS: usize = 5_000;
const MAX_LINKS_FOR_LLM: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    Home,
    About,
    Team,
    Company,
    Careers,
    Blog,
}

impl PageKind {
    fn label(self) -> &'static str {
        match self {
            Self::Home => "Homepage",
            Self::About => "About",
            Self::Team => "Team",
            Self::Company => "Company",
            Self::Careers => "Careers",
            Self::Blog => "Blog",
        }
    }
}

/// (kind, default path, path keywords used to find the real link on the homepage)
const SECTIONS: &[(PageKind, &str, &[&str])] = &[
    (PageKind::About, "/about", &["about"]),
    (
        PageKind::Team,
        "/team",
        &["team", "people", "founders", "leadership"],
    ),
    (PageKind::Company, "/company", &["company"]),
    (
        PageKind::Careers,
        "/careers",
        &["careers", "jobs", "join-us", "hiring", "work-with-us"],
    ),
    (PageKind::Blog, "/blog", &["blog"]),
];

#[derive(Debug, Clone)]
pub struct PageLink {
    pub url: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct ParsedPage {
    pub url: String,
    pub kind: PageKind,
    pub title: String,
    pub meta_description: String,
    pub text: String,
    pub links: Vec<PageLink>,
    /// Raw emails (mailto + visible text), lowercase, unfiltered.
    pub emails: Vec<String>,
}

fn selector(css: &'static str, cell: &'static OnceLock<Selector>) -> &'static Selector {
    cell.get_or_init(|| Selector::parse(css).expect("valid static selector"))
}

fn email_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"[A-Za-z0-9][A-Za-z0-9._%+-]*@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,24}",
        )
        .expect("valid email regex")
    })
}

const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "head", "iframe", "canvas", "object",
];
/// Inline elements are joined with a space; every other element starts a new line.
const INLINE_TAGS: &[&str] = &[
    "a", "abbr", "b", "bdi", "button", "cite", "code", "data", "em", "i", "kbd", "label", "mark",
    "q", "s", "small", "span", "strong", "sub", "sup", "time", "u", "var", "wbr", "img",
];

fn collect_text(el: ElementRef, out: &mut String) {
    for child in el.children() {
        if let Some(text) = child.value().as_text() {
            out.push_str(text);
        } else if let Some(child_el) = ElementRef::wrap(child) {
            let name = child_el.value().name();
            if SKIP_TAGS.contains(&name) {
                continue;
            }
            let sep = if INLINE_TAGS.contains(&name) {
                ' '
            } else {
                '\n'
            };
            out.push(sep);
            collect_text(child_el, out);
            out.push(sep);
        }
    }
}

/// Collapse whitespace within lines and drop empty lines.
fn normalize_text(raw: &str) -> String {
    raw.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn mailto_addresses(href: &str) -> Vec<String> {
    let body = &href["mailto:".len()..];
    let addrs = body.split('?').next().unwrap_or("");
    addrs
        .replace("%40", "@")
        .split(',')
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| a.contains('@') && !a.contains(' '))
        .collect()
}

/// Parse one HTML page into owned data (keeps the non-`Send` DOM out of async code).
pub fn parse_page(html: &str, page_url: &Url, kind: PageKind) -> ParsedPage {
    static A: OnceLock<Selector> = OnceLock::new();
    static TITLE: OnceLock<Selector> = OnceLock::new();
    static META_DESC: OnceLock<Selector> = OnceLock::new();
    static OG_DESC: OnceLock<Selector> = OnceLock::new();

    let doc = Html::parse_document(truncate_bytes(html, MAX_HTML_BYTES));

    let mut raw = String::new();
    collect_text(doc.root_element(), &mut raw);
    let text = normalize_text(&raw);

    let title = doc
        .select(selector("title", &TITLE))
        .next()
        .map(|t| normalize_text(&t.text().collect::<String>()).replace('\n', " "))
        .unwrap_or_default();
    let meta_description = doc
        .select(selector(r#"meta[name="description"]"#, &META_DESC))
        .chain(doc.select(selector(r#"meta[property="og:description"]"#, &OG_DESC)))
        .filter_map(|m| m.value().attr("content"))
        .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|c| !c.is_empty())
        .unwrap_or_default();

    let mut links = Vec::new();
    let mut emails: Vec<String> = Vec::new();
    for a in doc.select(selector("a[href]", &A)) {
        let href = a.value().attr("href").unwrap_or("").trim();
        if href.len() > 7 && href[..7].eq_ignore_ascii_case("mailto:") {
            emails.extend(mailto_addresses(href));
            continue;
        }
        let Ok(abs) = page_url.join(href) else {
            continue;
        };
        if abs.scheme() != "http" && abs.scheme() != "https" {
            continue;
        }
        let label = {
            let t = a.text().collect::<String>();
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if t.is_empty() {
                a.value()
                    .attr("aria-label")
                    .or_else(|| a.value().attr("title"))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            } else {
                t
            }
        };
        links.push(PageLink {
            url: abs.to_string(),
            label: truncate_chars(&label, 80),
        });
    }
    for m in email_regex().find_iter(&text) {
        emails.push(m.as_str().trim_end_matches('.').to_ascii_lowercase());
    }
    let mut seen = HashSet::new();
    emails.retain(|e| seen.insert(e.clone()));

    ParsedPage {
        url: page_url.to_string(),
        kind,
        title,
        meta_description,
        text,
        links,
        emails,
    }
}

fn normalize_start_url(website: &str) -> Option<Url> {
    let w = website.trim();
    if w.is_empty() {
        return None;
    }
    let with_scheme = if w.contains("://") {
        w.to_string()
    } else {
        format!("https://{w}")
    };
    let mut url = Url::parse(&with_scheme).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    url.host_str()?;
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

fn host_key(u: &Url) -> String {
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
    format!("{h}:{}", u.port_or_known_default().unwrap_or(0))
}

fn canonical(u: &str) -> String {
    match Url::parse(u) {
        Ok(mut p) => {
            p.set_fragment(None);
            let path = p.path().trim_end_matches('/').to_string();
            format!(
                "{}{}{}",
                host_key(&p),
                path,
                p.query().map(|q| format!("?{q}")).unwrap_or_default()
            )
        }
        Err(_) => u.trim_end_matches('/').to_string(),
    }
}

/// Choose up to `MAX_PAGES - 1` subpages: the homepage's own same-site link for each section
/// (shortest matching path), else the conventional default path.
pub fn plan_subpages(home: &ParsedPage, base: &Url) -> Vec<(PageKind, Url)> {
    const FILE_EXT: &[&str] = &[
        ".pdf", ".png", ".jpg", ".jpeg", ".svg", ".gif", ".zip", ".xml",
    ];
    let base_key = host_key(base);
    let site_links: Vec<Url> = home
        .links
        .iter()
        .filter_map(|l| Url::parse(&l.url).ok())
        .filter(|u| host_key(u) == base_key)
        .filter(|u| {
            let p = u.path().to_ascii_lowercase();
            p.len() > 1 && !FILE_EXT.iter().any(|e| p.ends_with(e))
        })
        .collect();

    let mut planned: Vec<(PageKind, Url)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([canonical(base.as_str())]);
    for (kind, default_path, keywords) in SECTIONS {
        if planned.len() >= MAX_PAGES - 1 {
            break;
        }
        let found = site_links
            .iter()
            .filter(|u| {
                let p = u.path().to_ascii_lowercase();
                keywords.iter().any(|k| p.contains(k))
            })
            .filter(|u| !seen.contains(&canonical(u.as_str())))
            .min_by_key(|u| u.path().len())
            .cloned();
        let mut target = found.or_else(|| base.join(default_path).ok());
        if let Some(t) = target.as_mut() {
            t.set_fragment(None);
            if seen.insert(canonical(t.as_str())) {
                planned.push((*kind, t.clone()));
            }
        }
    }
    planned
}

async fn fetch_html(http: &HttpClient, url: &str) -> Result<(String, String)> {
    let resp = tokio::time::timeout(PAGE_TIMEOUT, http.get_cached(url))
        .await
        .map_err(|_| anyhow!("timed out after {}s", PAGE_TIMEOUT.as_secs()))??;
    if !(200..300).contains(&resp.status) {
        return Err(anyhow!("HTTP {}", resp.status));
    }
    Ok((resp.final_url, resp.body))
}

// ---------------------------------------------------------------------------------------------
// Heuristic (no-AI) contact extraction
// ---------------------------------------------------------------------------------------------

const NAME_STOPWORDS: &[&str] = &[
    "about",
    "advisors",
    "all",
    "and",
    "are",
    "backed",
    "blog",
    "board",
    "book",
    "by",
    "call",
    "careers",
    "ceo",
    "chief",
    "co-founder",
    "cofounder",
    "company",
    "contact",
    "copyright",
    "cto",
    "customers",
    "demo",
    "director",
    "docs",
    "documentation",
    "engineer",
    "engineering",
    "faq",
    "for",
    "founder",
    "founders",
    "get",
    "head",
    "hiring",
    "home",
    "in",
    "inc",
    "investors",
    "join",
    "jobs",
    "labs",
    "learn",
    "leadership",
    "llc",
    "login",
    "love",
    "made",
    "manager",
    "meet",
    "more",
    "news",
    "of",
    "officer",
    "open",
    "our",
    "platform",
    "policy",
    "president",
    "press",
    "pricing",
    "privacy",
    "product",
    "read",
    "request",
    "reserved",
    "resources",
    "rights",
    "roles",
    "san",
    "sign",
    "solutions",
    "started",
    "support",
    "team",
    "terms",
    "the",
    "to",
    "up",
    "us",
    "vp",
    "we",
    "with",
    "york",
    "new",
    "view",
    "watch",
    "try",
    "free",
    "now",
    "start",
    "today",
    "series",
    "seed",
    "funding",
    "announcing",
    "introducing",
    "account",
    "executive",
    "lead",
    "senior",
    "staff",
    "principal",
    "sales",
    "marketing",
    "operations",
    "designer",
    "partner",
    "associate",
    "analyst",
    "specialist",
    "intern",
    "coordinator",
    "consultant",
    "advisor",
    "investor",
    "member",
    "recruiter",
    "scientist",
    "developer",
];

fn is_plausible_name(line: &str) -> bool {
    let l = line.trim();
    if l.len() < 4 || l.len() > 40 || l.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let tokens: Vec<&str> = l.split_whitespace().collect();
    if !(2..=4).contains(&tokens.len()) {
        return false;
    }
    tokens.iter().all(|t| {
        let first = t.chars().next().unwrap_or(' ');
        let lower = t
            .trim_matches(|c: char| c == '.' || c == ',')
            .to_lowercase();
        let all_caps_word = t.chars().count() > 2 && t.chars().all(|c| !c.is_lowercase());
        first.is_uppercase()
            && !all_caps_word
            && t.chars().all(|c| c.is_alphabetic() || "'’-.".contains(c))
            && !NAME_STOPWORDS.contains(&lower.as_str())
    })
}

fn is_leader_title(line: &str) -> bool {
    let l = line.trim();
    !l.is_empty()
        && l.len() <= 80
        && l.split_whitespace().count() <= 8
        && matches!(
            classify_title(l),
            RoleClass::Cto
                | RoleClass::Founder
                | RoleClass::Ceo
                | RoleClass::EngLeader
                | RoleClass::EngManager
        )
}

/// "Jane Doe Co-founder & CTO" (name and title in adjacent inline elements) → (name, title).
fn split_name_then_title(line: &str) -> Option<(&str, &str)> {
    let starts: Vec<usize> = line
        .char_indices()
        .filter(|(i, c)| *i > 0 && c.is_whitespace())
        .map(|(i, _)| i)
        .collect();
    for &cut in starts.iter().take(3).skip(1) {
        let (name, title) = (&line[..cut], line[cut..].trim());
        if is_plausible_name(name) && is_leader_title(title) {
            return Some((name, title));
        }
    }
    None
}

/// Find "Name\nTitle" and "Name, Title" / "Name — Title" pairs for founders and eng leaders.
pub fn heuristic_contacts(text: &str, company: &str) -> Vec<ContactCandidate> {
    const SEPARATORS: &[&str] = &[" — ", " – ", " - ", ", ", " | ", ": "];
    let company_lower = company.trim().to_lowercase();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut pool: Vec<ContactCandidate> = Vec::new();
    let mut push = |name: &str, title: &str| {
        if name.to_lowercase() == company_lower {
            return;
        }
        merge_candidate(
            &mut pool,
            ContactCandidate {
                name: name.trim().to_string(),
                title: title
                    .trim_matches(|c: char| c.is_whitespace() || ",;:|-–—".contains(c))
                    .to_string(),
                source: "site".into(),
                ..Default::default()
            },
        );
    };
    for (i, line) in lines.iter().enumerate() {
        let same_line = SEPARATORS
            .iter()
            .find_map(|sep| {
                line.split_once(sep)
                    .filter(|(n, t)| is_plausible_name(n) && is_leader_title(t))
            })
            .or_else(|| split_name_then_title(line));
        if let Some((name, title)) = same_line {
            push(name, title);
        } else if is_plausible_name(line) {
            let is_own_pair = |n: &str| {
                SEPARATORS
                    .iter()
                    .any(|sep| n.split_once(sep).is_some_and(|(a, _)| is_plausible_name(a)))
                    || split_name_then_title(n).is_some()
            };
            if let Some(next) = lines
                .get(i + 1)
                .filter(|n| is_leader_title(n) && !is_own_pair(n))
            {
                push(line, next);
            }
        }
    }
    pool
}

/// Does a LinkedIn slug / X handle plausibly belong to `name`?
fn social_matches_name(url: &str, name: &str) -> bool {
    let tokens = name_tokens(name);
    let (Some(first), Some(last)) = (tokens.first(), tokens.last()) else {
        return false;
    };
    if tokens.len() < 2 {
        return false;
    }
    let tail = url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let compact: String = tail.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let parts: Vec<&str> = tail.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    (parts.contains(&first.as_str()) && parts.contains(&last.as_str()))
        || compact.starts_with(&format!("{first}{last}"))
        || compact == format!("{}{last}", &first[..1])
}

fn attach_socials(contacts: &mut [ContactCandidate], linkedin: &[String], x: &[String]) {
    for c in contacts.iter_mut() {
        if c.linkedin.is_none() {
            c.linkedin = linkedin
                .iter()
                .filter(|l| is_person_linkedin(l))
                .find(|l| social_matches_name(l, &c.name))
                .cloned();
        }
        if c.x.is_none() {
            c.x = x.iter().find(|h| social_matches_name(h, &c.name)).cloned();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Aggregation
// ---------------------------------------------------------------------------------------------

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

/// Fold parsed pages into the crawl result (pure; no network, no AI).
pub fn aggregate_pages(company: &str, pages: &[ParsedPage], domains: &[String]) -> SiteCrawlResult {
    let mut res = SiteCrawlResult {
        pages_fetched: pages.iter().map(|p| p.url.clone()).collect(),
        ..Default::default()
    };

    let mut person_li = Vec::new();
    let mut company_li = Vec::new();
    let mut gh_counts: Vec<(String, usize)> = Vec::new();
    for link in pages.iter().flat_map(|p| p.links.iter()) {
        if let Some(li) = normalize_linkedin_url(&link.url) {
            if is_person_linkedin(&li) {
                push_unique(&mut person_li, li);
            } else {
                push_unique(&mut company_li, li);
            }
        } else if let Some(x) = normalize_x_url(&link.url) {
            push_unique(&mut res.x_urls, x);
        } else if link.url.contains("github.com") {
            if let Some(org) = org_from_url(&link.url) {
                match gh_counts
                    .iter_mut()
                    .find(|(o, _)| o.eq_ignore_ascii_case(&org))
                {
                    Some((_, n)) => *n += 1,
                    None => gh_counts.push((org, 1)),
                }
            }
        }
    }
    res.linkedin_urls = person_li.into_iter().chain(company_li).collect();

    // GitHub org: one matching the company/domain name wins; else the most-linked (first on ties).
    let compact = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let company_key = compact(company);
    let domain_label = domains
        .first()
        .and_then(|d| d.split('.').next())
        .map(compact)
        .unwrap_or_default();
    res.github_org = gh_counts
        .iter()
        .find(|(o, _)| {
            let k = compact(o);
            let prefix_of = |key: &str| key.len() >= 3 && k.starts_with(key);
            !k.is_empty() && (prefix_of(&company_key) || prefix_of(&domain_label))
        })
        .or_else(|| {
            gh_counts
                .iter()
                .enumerate()
                .max_by_key(|(i, (_, n))| (*n, std::cmp::Reverse(*i)))
                .map(|(_, g)| g)
        })
        .map(|(o, _)| o.clone());

    // Emails on the company's domain(s): personal first; role mailboxes only as a fallback.
    let mut personal = Vec::new();
    let mut generic = Vec::new();
    for e in pages.iter().flat_map(|p| p.emails.iter()) {
        if !domains.iter().any(|d| email_matches_domain(e, d)) || is_noreply_mailbox(e) {
            continue;
        }
        if is_generic_mailbox(e) {
            push_unique(&mut generic, e.clone());
        } else {
            push_unique(&mut personal, e.clone());
        }
    }
    res.emails = if personal.is_empty() {
        generic
    } else {
        personal
    };

    // Product summary: homepage meta description → about meta → first homepage line.
    let by_kind = |k: PageKind| pages.iter().find(|p| p.kind == k);
    res.product_summary = by_kind(PageKind::Home)
        .map(|p| p.meta_description.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| by_kind(PageKind::About).map(|p| p.meta_description.clone()))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            by_kind(PageKind::Home).map(|p| truncate_chars(&p.text.replace('\n', " "), 300))
        })
        .unwrap_or_default();

    // Excerpt for briefs: homepage + about/company/team text.
    let mut excerpt = String::new();
    for kind in [
        PageKind::Home,
        PageKind::About,
        PageKind::Company,
        PageKind::Team,
    ] {
        if let Some(p) = by_kind(kind).filter(|p| !p.text.is_empty()) {
            excerpt.push_str(&format!(
                "## {} ({})\n{}\n\n",
                kind.label(),
                p.url,
                truncate_chars(&p.text, EXCERPT_PER_PAGE_CHARS)
            ));
        }
    }
    res.raw_excerpt = truncate_chars(excerpt.trim(), EXCERPT_TOTAL_CHARS);

    // Heuristic people extraction (blog posts mention too many unrelated people).
    let mut contacts: Vec<ContactCandidate> = Vec::new();
    for p in pages.iter().filter(|p| p.kind != PageKind::Blog) {
        for c in heuristic_contacts(&p.text, company) {
            merge_candidate(&mut contacts, c);
        }
    }
    let (li, x) = (res.linkedin_urls.clone(), res.x_urls.clone());
    attach_socials(&mut contacts, &li, &x);
    res.contacts = contacts;
    res
}

// ---------------------------------------------------------------------------------------------
// AI-assisted team extraction
// ---------------------------------------------------------------------------------------------

fn mentions_leadership(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "founder",
        "ceo",
        "cto",
        "head of engineering",
        "vp of engineering",
        "our team",
    ]
    .iter()
    .any(|k| t.contains(k))
}

/// Text sent to the AI: team/about/company pages first, then the social links with their labels.
fn build_llm_input(pages: &[ParsedPage]) -> String {
    let mut s = String::new();
    for kind in [
        PageKind::Team,
        PageKind::About,
        PageKind::Company,
        PageKind::Home,
        PageKind::Careers,
    ] {
        for p in pages
            .iter()
            .filter(|p| p.kind == kind && !p.text.is_empty())
        {
            s.push_str(&format!(
                "=== {} page: {} ===\n{}\n\n",
                kind.label(),
                p.url,
                truncate_chars(&p.text, LLM_PER_PAGE_CHARS)
            ));
        }
    }
    let mut social = Vec::new();
    for link in pages
        .iter()
        .filter(|p| p.kind != PageKind::Blog)
        .flat_map(|p| &p.links)
    {
        let url = normalize_linkedin_url(&link.url).or_else(|| normalize_x_url(&link.url));
        if let Some(u) = url {
            let line = if link.label.is_empty() {
                format!("- {u}")
            } else {
                format!("- {} → {u}", link.label)
            };
            if !social.contains(&line) {
                social.push(line);
            }
        }
    }
    if !social.is_empty() {
        social.truncate(MAX_LINKS_FOR_LLM);
        // Put links first so truncation of long pages never drops them.
        s = format!(
            "=== Social links found on the site ===\n{}\n\n{s}",
            social.join("\n")
        );
    }
    s
}

/// Keep only AI contacts whose name (and links/emails) are actually present in the source.
fn validate_llm_contacts(
    resp: TeamExtractResponse,
    source_text: &str,
    known: &SiteCrawlResult,
    all_emails: &[String],
) -> Vec<ContactCandidate> {
    let hay = source_text.to_lowercase();
    resp.contacts
        .into_iter()
        .filter_map(|c| {
            let name = c.name.trim().to_string();
            let tokens = name_tokens(&name);
            let present = !name.is_empty()
                && (hay.contains(&name.to_lowercase())
                    || (tokens.len() >= 2 && tokens.iter().all(|t| hay.contains(t.as_str()))));
            if !present {
                tracing::debug!(%name, "dropping AI team contact not found in page text");
                return None;
            }
            let linkedin = c
                .linkedin
                .as_deref()
                .and_then(normalize_linkedin_url)
                .filter(|l| known.linkedin_urls.contains(l));
            let x =
                c.x.as_deref()
                    .and_then(normalize_x_url)
                    .filter(|x| known.x_urls.contains(x));
            let email = c
                .email
                .map(|e| e.trim().to_ascii_lowercase())
                .filter(|e| all_emails.contains(e) || hay.contains(e.as_str()));
            Some(ContactCandidate {
                name,
                title: c.title.trim().to_string(),
                email_confidence: email.as_ref().map(|_| "site:listed".to_string()),
                email,
                linkedin,
                x,
                bio: None,
                source: "site_ai".into(),
            })
        })
        .collect()
}

pub async fn crawl_company_site(
    http: &HttpClient,
    company: &str,
    website: &str,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
) -> SiteCrawlResult {
    crawl_company_site_for_channel(
        http,
        company,
        website,
        runner,
        extract_cfg,
        crate::models::CHANNEL_STARTUP,
    )
    .await
}

/// [`crawl_company_site`] for a lead's outreach channel: the AI team extraction looks for
/// hiring managers and university recruiters at established companies (`"company"`) and for
/// founders and engineering leaders at startups.
pub async fn crawl_company_site_for_channel(
    http: &HttpClient,
    company: &str,
    website: &str,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
    channel: &str,
) -> SiteCrawlResult {
    let Some(start) = normalize_start_url(website) else {
        let mut res = SiteCrawlResult::default();
        if !website.trim().is_empty() {
            res.warnings.push(format!(
                "Website crawl skipped for {company}: invalid URL '{website}'"
            ));
        }
        return res;
    };

    // Homepage (follows redirects; later pages are resolved against the final origin).
    let (home_final, home_html) = match fetch_html(http, start.as_str()).await {
        Ok(v) => v,
        Err(e) => {
            return SiteCrawlResult {
                warnings: vec![format!(
                    "Website crawl for {company}: homepage {start} failed: {e:#}"
                )],
                ..Default::default()
            };
        }
    };
    let base = Url::parse(&home_final).unwrap_or_else(|_| start.clone());
    let mut domains: Vec<String> = Vec::new();
    for u in [start.as_str(), base.as_str()] {
        if let Some(d) = domain_from_website(u) {
            push_unique(&mut domains, d);
        }
    }

    let home = parse_page(&home_html, &base, PageKind::Home);
    let plan = plan_subpages(&home, &base);
    let mut seen: HashSet<String> = HashSet::from([canonical(&home_final)]);
    let mut pages = vec![home];
    for (kind, url) in plan.into_iter().take(MAX_PAGES - 1) {
        // Optional pages: 404s / timeouts are expected and not worth a warning.
        let Ok((final_url, html)) = fetch_html(http, url.as_str()).await else {
            continue;
        };
        if !seen.insert(canonical(&final_url)) {
            continue; // redirected back to a page we already have (e.g. /team → /)
        }
        let page_url = Url::parse(&final_url).unwrap_or(url);
        pages.push(parse_page(&html, &page_url, kind));
    }

    let mut res = aggregate_pages(company, &pages, &domains);

    let has_team_text = pages.iter().any(|p| {
        matches!(p.kind, PageKind::About | PageKind::Team | PageKind::Company) && !p.text.is_empty()
    }) || pages.iter().any(|p| mentions_leadership(&p.text));
    if let (Some(runner), true) = (runner, has_team_text) {
        let input = build_llm_input(&pages);
        let (system_prompt, user_prompt, schema) =
            build_team_extract_prompt_for(company, &input, channel);
        let req = LlmRequest {
            system_prompt,
            user_prompt,
            json_schema: Some(schema),
            task_kind: TaskKind::Extract,
        };
        match run_json_with_retry::<TeamExtractResponse>(runner, &req, extract_cfg).await {
            Ok(resp) => {
                if let Some(summary) = resp
                    .product_summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    res.product_summary = summary.to_string();
                }
                let all_emails: Vec<String> = pages.iter().flat_map(|p| p.emails.clone()).collect();
                let mut contacts = validate_llm_contacts(resp, &input, &res, &all_emails);
                for c in std::mem::take(&mut res.contacts) {
                    merge_candidate(&mut contacts, c);
                }
                attach_socials(&mut contacts, &res.linkedin_urls, &res.x_urls);
                res.contacts = contacts;
            }
            Err(e) => res
                .warnings
                .push(format!("AI team extraction failed for {company}: {e:#}")),
        }
    }
    res
}

#[cfg(test)]
pub(crate) mod test_support {
    use axum::http::StatusCode;
    use axum::response::{Html, IntoResponse};
    use axum::Router;
    use std::collections::HashMap;
    use std::sync::Arc;

    /// Serve fixed HTML pages on 127.0.0.1:<random>; unknown paths 404. Returns the base URL.
    pub async fn spawn_test_site(pages: Vec<(&'static str, String)>) -> String {
        let pages: Arc<HashMap<String, String>> =
            Arc::new(pages.into_iter().map(|(p, h)| (p.to_string(), h)).collect());
        let app = Router::new().fallback(move |uri: axum::http::Uri| {
            let pages = pages.clone();
            async move {
                match pages.get(uri.path()) {
                    Some(html) => Html(html.clone()).into_response(),
                    None => (StatusCode::NOT_FOUND, "not found").into_response(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    pub fn fast_http(cache_dir: &std::path::Path) -> crate::http::HttpClient {
        let cfg = crate::config::HttpConfig {
            request_delay_ms: 0,
            timeout_secs: 5,
            ..Default::default()
        };
        crate::http::HttpClient::new(cfg, cache_dir.to_path_buf()).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::ai::test_support::{test_stage_cfg, MockRunner};

    const HOME: &str = r#"<html><head><title>Acme — AI for invoices</title>
        <meta name="description" content="Acme automates  accounts-payable with LLM agents.">
        <script>var tracking = "jane@acme.ai";</script><style>.x{}</style></head>
        <body><nav><a href="/about-us">About</a> <a href="/our-team">Team</a>
        <a href="https://jobs.ashbyhq.com/acme">Careers</a> <a href="/blog">Blog</a>
        <a href="/press-kit.pdf">Press kit</a></nav>
        <main><h1>Invoices, handled.</h1><p>Acme reads invoices and pays vendors.</p>
        <noscript>Enable JS please</noscript></main>
        <footer><a href="https://github.com/acme-ai">GitHub</a>
        <a href="https://twitter.com/acmeai">X</a>
        <a href="https://www.linkedin.com/company/acme-ai/">LinkedIn</a>
        <a href="mailto:hello@acme.ai?subject=Hi">Email us</a></footer></body></html>"#;

    const TEAM: &str = r#"<html><body><h2>Meet the team</h2>
        <div class="card"><h3>Jane Doe</h3><p>Co-founder &amp; CTO</p>
          <a href="https://www.linkedin.com/in/jane-doe-12ab/" aria-label="Jane on LinkedIn"></a></div>
        <div class="card"><h3>Ben Ortiz</h3><p>Co-founder &amp; CEO</p>
          <a href="https://x.com/benortiz">@benortiz</a></div>
        <div class="card"><h3>Sam Lee</h3><p>Account Executive</p></div>
        <p>Investors: Big Fund</p><p>Reach Jane at jane@acme.ai or recruiting@acme.ai, not bob@other.com.</p>
        <a href="https://github.com/torvalds">Linus</a>
        </body></html>"#;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn parse_page_strips_scripts_and_collects_links() {
        let p = parse_page(HOME, &url("https://acme.ai/"), PageKind::Home);
        assert_eq!(p.title, "Acme — AI for invoices");
        assert_eq!(
            p.meta_description,
            "Acme automates accounts-payable with LLM agents."
        );
        assert!(p.text.contains("Invoices, handled."));
        assert!(
            !p.text.contains("tracking"),
            "script text leaked: {}",
            p.text
        );
        assert!(!p.text.contains(".x{}"));
        assert!(!p.text.contains("Enable JS"));
        assert!(p
            .links
            .iter()
            .any(|l| l.url == "https://acme.ai/about-us" && l.label == "About"));
        assert_eq!(p.emails, vec!["hello@acme.ai"]);
    }

    #[test]
    fn plan_prefers_homepage_links_then_defaults() {
        let base = url("https://acme.ai/");
        let home = parse_page(HOME, &base, PageKind::Home);
        let plan: Vec<(PageKind, String)> = plan_subpages(&home, &base)
            .into_iter()
            .map(|(k, u)| (k, u.path().to_string()))
            .collect();
        assert_eq!(
            plan,
            vec![
                (PageKind::About, "/about-us".to_string()),
                (PageKind::Team, "/our-team".to_string()),
                (PageKind::Company, "/company".to_string()),
                (PageKind::Careers, "/careers".to_string()),
                (PageKind::Blog, "/blog".to_string()),
            ]
        );
        assert!(plan.len() < MAX_PAGES);
    }

    #[test]
    fn heuristic_finds_leaders_only() {
        let text = "Meet the team\nJane Doe\nCo-founder & CTO\nBen Ortiz\nCo-founder & CEO\n\
                    Sam Lee\nAccount Executive\nPat Kim — VP of Engineering\nOur Team\nFounders\n\
                    Lia Wong Head of Engineering\nMeet Our CTO\n\
                    We are founders who love building great products for everyone everywhere";
        let found = heuristic_contacts(text, "Acme");
        let names: Vec<_> = found
            .iter()
            .map(|c| (c.name.as_str(), c.title.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Jane Doe", "Co-founder & CTO"),
                ("Ben Ortiz", "Co-founder & CEO"),
                ("Pat Kim", "VP of Engineering"),
                ("Lia Wong", "Head of Engineering"),
            ]
        );
    }

    #[test]
    fn aggregate_filters_emails_and_picks_company_github() {
        let base = url("https://acme.ai/");
        let pages = vec![
            parse_page(HOME, &base, PageKind::Home),
            parse_page(TEAM, &url("https://acme.ai/our-team"), PageKind::Team),
        ];
        let res = aggregate_pages("Acme", &pages, &["acme.ai".to_string()]);
        assert_eq!(res.github_org.as_deref(), Some("acme-ai"));
        assert_eq!(
            res.emails,
            vec!["jane@acme.ai"],
            "personal beats generic; off-domain dropped"
        );
        assert_eq!(
            res.linkedin_urls,
            vec![
                "https://www.linkedin.com/in/jane-doe-12ab",
                "https://www.linkedin.com/company/acme-ai"
            ]
        );
        assert!(res.x_urls.contains(&"https://x.com/acmeai".to_string()));
        assert_eq!(
            res.product_summary,
            "Acme automates accounts-payable with LLM agents."
        );
        assert!(res
            .raw_excerpt
            .starts_with("## Homepage (https://acme.ai/)"));
        assert!(res.raw_excerpt.contains("## Team"));

        let jane = res.contacts.iter().find(|c| c.name == "Jane Doe").unwrap();
        assert_eq!(jane.title, "Co-founder & CTO");
        assert_eq!(
            jane.linkedin.as_deref(),
            Some("https://www.linkedin.com/in/jane-doe-12ab")
        );
        let ben = res.contacts.iter().find(|c| c.name == "Ben Ortiz").unwrap();
        assert_eq!(ben.x.as_deref(), Some("https://x.com/benortiz"));
        assert!(res.contacts.iter().all(|c| c.name != "Sam Lee"));
    }

    #[test]
    fn generic_emails_used_only_without_personal_ones() {
        let pages = vec![parse_page(HOME, &url("https://acme.ai/"), PageKind::Home)];
        let res = aggregate_pages("Acme", &pages, &["acme.ai".to_string()]);
        assert_eq!(res.emails, vec!["hello@acme.ai"]);
    }

    #[test]
    fn social_name_matching() {
        assert!(social_matches_name(
            "https://www.linkedin.com/in/jane-doe-12ab",
            "Jane Doe"
        ));
        assert!(social_matches_name("https://x.com/JaneDoe", "Jane Doe"));
        assert!(social_matches_name("https://x.com/jdoe", "Jane Doe"));
        assert!(!social_matches_name("https://x.com/acmeai", "Jane Doe"));
        assert!(!social_matches_name(
            "https://www.linkedin.com/in/john-doe",
            "Jane Doe"
        ));
    }

    #[tokio::test]
    async fn crawl_empty_or_invalid_website_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let http = fast_http(tmp.path());
        let res = crawl_company_site(&http, "Acme", "", None, &test_stage_cfg()).await;
        assert!(res.pages_fetched.is_empty() && res.warnings.is_empty());
        let res = crawl_company_site(&http, "Acme", "ftp://acme.ai", None, &test_stage_cfg()).await;
        assert!(res.warnings[0].contains("invalid URL"));
    }

    #[tokio::test]
    async fn crawl_live_local_site_without_ai() {
        let base = spawn_test_site(vec![
            ("/", HOME.to_string()),
            ("/our-team", TEAM.to_string()),
            (
                "/about-us",
                "<html><body><p>Founded in 2025 in SF.</p></body></html>".into(),
            ),
        ])
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let http = fast_http(tmp.path());
        let res = crawl_company_site(&http, "Acme", &base, None, &test_stage_cfg()).await;

        assert_eq!(res.pages_fetched.len(), 3, "{:?}", res.pages_fetched);
        assert!(res.warnings.is_empty(), "{:?}", res.warnings);
        assert_eq!(res.github_org.as_deref(), Some("acme-ai"));
        assert!(res.contacts.iter().any(|c| c.name == "Jane Doe"));
        assert!(res.raw_excerpt.contains("Founded in 2025"));
    }

    #[tokio::test]
    async fn crawl_reports_unreachable_homepage() {
        let base = spawn_test_site(vec![]).await;
        let tmp = tempfile::tempdir().unwrap();
        let http = fast_http(tmp.path());
        let res = crawl_company_site(&http, "Acme", &base, None, &test_stage_cfg()).await;
        assert!(res.pages_fetched.is_empty());
        assert!(res.warnings[0].contains("HTTP 404"), "{:?}", res.warnings);
    }

    #[tokio::test]
    async fn crawl_with_ai_validates_extracted_contacts() {
        let base = spawn_test_site(vec![
            ("/", HOME.to_string()),
            ("/our-team", TEAM.to_string()),
        ])
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let http = fast_http(tmp.path());
        let runner = MockRunner::new([r#"{
            "contacts": [
              {"name": "Jane Doe", "title": "Co-founder & CTO",
               "linkedin": "https://linkedin.com/in/jane-doe-12ab/", "x": null, "email": "jane@acme.ai"},
              {"name": "Ghost Person", "title": "CEO", "linkedin": null, "x": null, "email": null},
              {"name": "Ben Ortiz", "title": "Co-founder & CEO",
               "linkedin": "https://linkedin.com/in/made-up", "x": null, "email": "ben@acme.ai"}
            ],
            "product_summary": "Acme builds LLM agents that process and pay supplier invoices."
        }"#]);
        let res = crawl_company_site(&http, "Acme", &base, Some(&runner), &test_stage_cfg()).await;

        assert_eq!(runner.call_count(), 1);
        let req = runner.request(0);
        assert_eq!(req.task_kind, TaskKind::Extract);
        assert!(req.json_schema.is_some());
        assert!(req
            .user_prompt
            .contains("Jane on LinkedIn → https://www.linkedin.com/in/jane-doe-12ab"));

        assert_eq!(
            res.product_summary,
            "Acme builds LLM agents that process and pay supplier invoices."
        );
        assert!(
            res.contacts.iter().all(|c| c.name != "Ghost Person"),
            "hallucinated person kept"
        );
        let jane = res.contacts.iter().find(|c| c.name == "Jane Doe").unwrap();
        assert_eq!(jane.email.as_deref(), Some("jane@acme.ai"));
        assert_eq!(
            jane.linkedin.as_deref(),
            Some("https://www.linkedin.com/in/jane-doe-12ab")
        );
        assert_eq!(jane.source, "site_ai,site");
        let ben = res.contacts.iter().find(|c| c.name == "Ben Ortiz").unwrap();
        assert_eq!(ben.linkedin, None, "unknown LinkedIn URL must be dropped");
        assert_eq!(
            ben.email, None,
            "email not present on the site must be dropped"
        );
        assert_eq!(ben.x.as_deref(), Some("https://x.com/benortiz"));
    }

    #[tokio::test]
    async fn crawl_ai_failure_falls_back_to_heuristics() {
        let base = spawn_test_site(vec![
            ("/", HOME.to_string()),
            ("/our-team", TEAM.to_string()),
        ])
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let http = fast_http(tmp.path());
        let runner = MockRunner::new(["nope", "still nope"]);
        let res = crawl_company_site(&http, "Acme", &base, Some(&runner), &test_stage_cfg()).await;
        assert_eq!(runner.call_count(), 2);
        assert!(res
            .warnings
            .iter()
            .any(|w| w.contains("AI team extraction failed")));
        assert!(res
            .contacts
            .iter()
            .any(|c| c.name == "Jane Doe" && c.source == "site"));
    }
}
