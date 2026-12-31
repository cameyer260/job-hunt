//! Company / title / location / URL canonicalization and deterministic IDs.
//!
//! Everything here is pure and deterministic so that IDs stay stable across runs and
//! deduplication behaves identically in the CLI, the UI, and tests.

use regex::{Captures, Regex};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::LazyLock;
use url::Url;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex must compile")
}

// ---------------------------------------------------------------------------
// Company names
// ---------------------------------------------------------------------------

/// Strictly legal-entity suffixes. Distinguishing words like `labs` / `technologies` /
/// `ai` are intentionally NOT stripped ("Scale Labs" must not collapse into "Scale").
const LEGAL_SUFFIXES: &[&str] = &[
    "inc",
    "incorporated",
    "llc",
    "llp",
    "ltd",
    "limited",
    "corp",
    "corporation",
    "co",
    "plc",
    "lp",
    "gmbh",
    "pbc",
];

/// Lowercase, strip punctuation and trailing legal suffixes (`Inc`, `LLC`, `Ltd`, `Corp`,
/// `Co`, `PLC`, `LP`, `GmbH`, ...), collapse whitespace.
///
/// Runs of single-letter tokens are joined so `J.P. Morgan` == `JP Morgan` and
/// `L.L.C.` is recognised as `llc`.
pub fn normalize_company(name: &str) -> String {
    let lowered = name
        .trim()
        .to_lowercase()
        .replace(['\'', '’', '‘', '`'], "");
    let spaced: String = lowered
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let mut tokens = merge_single_letter_runs(spaced.split_whitespace());
    while tokens.len() > 1
        && tokens
            .last()
            .is_some_and(|t| LEGAL_SUFFIXES.contains(&t.as_str()))
    {
        tokens.pop();
    }
    tokens.join(" ")
}

/// Whitespace-free company key used for matching (`Scale AI` == `ScaleAI` == `Scale.ai`).
pub fn company_match_key(name: &str) -> String {
    normalize_company(name).replace(' ', "")
}

fn merge_single_letter_runs<'a>(tokens: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut run = String::new();
    for tok in tokens {
        let is_letter = tok.chars().count() == 1 && tok.chars().all(char::is_alphabetic);
        if is_letter {
            run.push_str(tok);
        } else {
            if !run.is_empty() {
                out.push(std::mem::take(&mut run));
            }
            out.push(tok.to_string());
        }
    }
    if !run.is_empty() {
        out.push(run);
    }
    out
}

// ---------------------------------------------------------------------------
// Titles
// ---------------------------------------------------------------------------

static ALIAS_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(software engineering|full[- ]?stack|front[- ]end|back[- ]end|dev[- ]?ops|swe|sde|fde|engr|eng|sre|dev|fs|fe|be|ml|sw)\b",
    )
});

static COOP_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bco[- ]?ops?\b"));
static ONSITE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bon[- ]site\b"));

/// Case-insensitive whole-word alias expansion (`SWE` -> `software engineer`,
/// `FDE` -> `forward deployed engineer`, `Full-Stack` -> `full stack`, ...).
/// Expanded words are emitted lowercase; all other text is left untouched.
pub fn expand_title_aliases(title: &str) -> String {
    ALIAS_RE
        .replace_all(title, |caps: &Captures| {
            let m = caps[1].to_ascii_lowercase();
            let key: String = m.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            match key.as_str() {
                "softwareengineering" => "software engineer",
                "fullstack" | "fs" => "full stack",
                "frontend" | "fe" => "frontend",
                "backend" | "be" => "backend",
                "devops" => "devops",
                "swe" => "software engineer",
                "sde" => "software development engineer",
                "fde" => "forward deployed engineer",
                "engr" | "eng" => "engineer",
                "sre" => "site reliability engineer",
                "dev" => "developer",
                "ml" => "machine learning",
                "sw" => "software",
                _ => return caps[0].to_string(),
            }
            .to_string()
        })
        .into_owned()
}

const TITLE_BOILERPLATE: &[&str] = &[
    "summer",
    "fall",
    "autumn",
    "spring",
    "winter",
    "intern",
    "interns",
    "internship",
    "internships",
    "coop",
    "undergraduate",
    "undergrad",
    "university",
    "campus",
    "usa",
    "us",
    // Degree tags ("BS/MS", "Bachelor's") don't change which role it is.
    "bachelors",
    "bachelor",
    "bs",
    "ba",
    "bsc",
    "ms",
    "msc",
    "masters",
    // Work-arrangement / program tags.
    "remote",
    "hybrid",
    "onsite",
    "career",
    "careers",
    "program",
    "programme",
    "student",
    "students",
    // Connector words ("Summer or Winter", "Intern for the Platform team").
    "a",
    "an",
    "and",
    "or",
    "the",
    "of",
    "for",
    "to",
    "at",
    "with",
    "in",
    "on",
];

const SEASON_WORDS: &[&str] = &["summer", "fall", "autumn", "spring", "winter"];

fn is_year_token(tok: &str) -> bool {
    tok.len() == 4
        && tok.chars().all(|c| c.is_ascii_digit())
        && (tok.starts_with("19") || tok.starts_with("20"))
}

/// Lowercase, expand aliases, strip season/year/intern boilerplate and punctuation, collapse
/// whitespace. `"SWE Intern (Summer '27)"` and `"Software Engineering Intern, Summer 2027"`
/// both normalize to `"software engineer"`.
pub fn normalize_title(title: &str) -> String {
    let lowered = title.trim().to_lowercase().replace(['’', '‘', '`'], "'");
    let expanded = expand_title_aliases(&lowered);
    let no_coop = COOP_RE.replace_all(&expanded, " coop ");
    let no_coop = ONSITE_RE.replace_all(&no_coop, " onsite ");
    // Apostrophes join ("bachelor's" -> "bachelors"); other punctuation separates.
    let spaced: String = no_coop
        .chars()
        .filter(|&c| c != '\'')
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let raw_tokens: Vec<&str> = spaced.split_whitespace().collect();

    let mut out: Vec<&str> = Vec::new();
    let mut prev_was_season = false;
    for (i, tok) in raw_tokens.iter().enumerate() {
        let tok = *tok;
        let is_season = SEASON_WORDS.contains(&tok);
        let two_digit_year =
            prev_was_season && tok.len() == 2 && tok.chars().all(|c| c.is_ascii_digit());
        prev_was_season = is_season;
        let early_careers = tok == "early"
            && raw_tokens
                .get(i + 1)
                .is_some_and(|n| *n == "career" || *n == "careers");
        if TITLE_BOILERPLATE.contains(&tok) || is_year_token(tok) || two_digit_year || early_careers
        {
            continue;
        }
        let tok = if tok == "engineering" {
            "engineer"
        } else {
            tok
        };
        if out.last() == Some(&tok) {
            continue;
        }
        out.push(tok);
    }

    if out.is_empty() {
        // Title was nothing but boilerplate (e.g. "Intern"): fall back to the cleaned title so
        // distinct roles never collapse into an empty key.
        return raw_tokens.join(" ");
    }
    out.join(" ")
}

/// Order-insensitive role key for "same role?" comparisons: `normalize_title` tokens, minus a
/// leading copy of the company name ("NVIDIA 2027 Internships: Software Engineering" at
/// NVIDIA -> "engineer software"), sorted and de-duplicated.
pub fn title_match_key(company: &str, title: &str) -> String {
    let norm = normalize_title(title);
    let company_norm = normalize_company(company);
    let mut tokens: Vec<&str> = norm.split_whitespace().collect();
    let company_tokens: Vec<&str> = company_norm.split_whitespace().collect();
    if !company_tokens.is_empty()
        && tokens.len() > company_tokens.len()
        && tokens[..company_tokens.len()] == company_tokens[..]
    {
        tokens.drain(..company_tokens.len());
    }
    tokens.sort_unstable();
    tokens.dedup();
    tokens.join(" ")
}

/// Lowercase, punctuation-free, whitespace-collapsed location used inside ID keys.
pub fn normalize_location(location: &str) -> String {
    location
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// URLs
// ---------------------------------------------------------------------------

fn is_placeholder_text(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "" | "n/a" | "na" | "none" | "null" | "-" | "--" | "tbd" | "unknown" | "#"
    )
}

/// Placeholder hosts that never identify a real job (Simplify exports use `https://example.com/`).
fn is_placeholder_host(host: &str) -> bool {
    matches!(
        host,
        "example.com" | "example.org" | "example.net" | "localhost"
    ) || host.ends_with(".example.com")
}

fn host_is(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn parse_url_lenient(raw: &str) -> Option<Url> {
    let s = raw.trim();
    if is_placeholder_text(s) || s.chars().any(char::is_whitespace) {
        return None;
    }
    let with_scheme = if s.contains("://") {
        s.to_string()
    } else if let Some(rest) = s.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        format!("https://{s}")
    };
    let url = Url::parse(&with_scheme).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(url)
}

fn clean_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

fn path_segments(url: &Url) -> Vec<String> {
    url.path_segments()
        .map(|segs| segs.filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Tracking / attribution query params that never identify a job.
/// Job-identifying params (`gh_jid`, `ashby_jid`, `pid`, `id`, `jobId`, ...) are kept.
fn is_tracking_param(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.starts_with("utm_")
        || matches!(
            k.as_str(),
            "gh_src"
                | "ref"
                | "refs"
                | "referrer"
                | "ref_src"
                | "source"
                | "src"
                | "lever-source"
                | "lever-source[]"
                | "lever-origin"
                | "lever-via"
                | "fbclid"
                | "gclid"
                | "dclid"
                | "msclkid"
                | "mc_cid"
                | "mc_eid"
                | "_hsenc"
                | "_hsmi"
                | "trk"
                | "trackingid"
                | "igshid"
                | "li_fat_id"
        )
}

fn detect_ats(host: &str, query: &[(String, String)]) -> Option<&'static str> {
    let ats = if host_is(host, "greenhouse.io") {
        "greenhouse"
    } else if host_is(host, "lever.co") {
        "lever"
    } else if host_is(host, "ashbyhq.com") {
        "ashby"
    } else if host_is(host, "myworkdayjobs.com") || host_is(host, "myworkdaysite.com") {
        "workday"
    } else if host_is(host, "smartrecruiters.com") {
        "smartrecruiters"
    } else if host == "ats.rippling.com" || host == "api.rippling.com" {
        "rippling"
    } else if host == "jobs.gem.com" || host == "api.gem.com" {
        "gem"
    } else if host_is(host, "icims.com") {
        "icims"
    } else if host_is(host, "jobvite.com") {
        "jobvite"
    } else if host_is(host, "workable.com") {
        "workable"
    } else if host_is(host, "bamboohr.com") {
        "bamboohr"
    } else if host_is(host, "eightfold.ai") {
        "eightfold"
    } else if query.iter().any(|(k, _)| k.eq_ignore_ascii_case("gh_jid")) {
        // Greenhouse board embedded on a company careers page.
        "greenhouse"
    } else if query
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("ashby_jid"))
    {
        "ashby"
    } else {
        return None;
    };
    Some(ats)
}

fn strip_trailing_segments(segs: &mut Vec<String>, drop: &[&str]) {
    while segs
        .last()
        .is_some_and(|s| drop.iter().any(|d| s.eq_ignore_ascii_case(d)))
    {
        segs.pop();
    }
}

/// ATS-specific canonical forms. Returns `None` to fall back to generic cleaning.
fn canonicalize_ats(
    ats: &str,
    host: &str,
    segs: &[String],
    query: &[(String, String)],
) -> Option<String> {
    let q = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    match ats {
        "greenhouse" if host_is(host, "greenhouse.io") => {
            let base = if host.contains(".eu.") || host.starts_with("eu.") {
                "https://boards.eu.greenhouse.io"
            } else {
                "https://boards.greenhouse.io"
            };
            // boards-api.greenhouse.io/v1/boards/{co}/jobs/{id}
            if segs.len() >= 5 && segs[0] == "v1" && segs[1] == "boards" && segs[3] == "jobs" {
                return Some(format!("{base}/{}/jobs/{}", segs[2], segs[4]));
            }
            // /embed/job_app?for={co}&token={id}
            if segs.first().is_some_and(|s| s == "embed") {
                if let (Some(co), Some(token)) = (q("for"), q("token")) {
                    return Some(format!("{base}/{co}/jobs/{token}"));
                }
                if let Some(co) = q("for") {
                    return Some(format!("{base}/{co}"));
                }
                return None;
            }
            if segs.len() >= 3 && segs[1] == "jobs" {
                return Some(format!("{base}/{}/jobs/{}", segs[0], segs[2]));
            }
            if segs.len() == 1 {
                return Some(format!("{base}/{}", segs[0]));
            }
            None
        }
        "lever" => {
            let base = if host.contains(".eu.") {
                "https://jobs.eu.lever.co"
            } else {
                "https://jobs.lever.co"
            };
            // api.lever.co/v0/postings/{co}/{id}
            if host.starts_with("api.") {
                if segs.len() >= 4 && segs[0] == "v0" && segs[1] == "postings" {
                    return Some(format!("{base}/{}/{}", segs[2], segs[3]));
                }
                return None;
            }
            let mut s = segs.to_vec();
            strip_trailing_segments(&mut s, &["apply"]);
            match s.len() {
                0 => None,
                1 => Some(format!("{base}/{}", s[0])),
                _ => Some(format!("{base}/{}/{}", s[0], s[1])),
            }
        }
        "ashby" if host_is(host, "ashbyhq.com") => {
            let mut s = segs.to_vec();
            strip_trailing_segments(&mut s, &["application", "apply"]);
            match s.len() {
                0 => None,
                1 => Some(format!("https://jobs.ashbyhq.com/{}", s[0])),
                _ => Some(format!("https://jobs.ashbyhq.com/{}/{}", s[0], s[1])),
            }
        }
        "workday" => {
            let mut s = segs.to_vec();
            if s.first().is_some_and(|first| is_locale_segment(first)) {
                s.remove(0);
            }
            strip_trailing_segments(
                &mut s,
                &[
                    "apply",
                    "applymanually",
                    "autofillwithresume",
                    "usemylastapplication",
                    "login",
                ],
            );
            Some(
                format!("https://{host}/{}", s.join("/"))
                    .trim_end_matches('/')
                    .to_string(),
            )
        }
        "smartrecruiters" | "rippling" | "gem" | "icims" | "jobvite" | "workable"
            if !matches!(ats, "rippling" | "gem") || !host.starts_with("api.") =>
        {
            let mut s = segs.to_vec();
            strip_trailing_segments(&mut s, &["apply", "application"]);
            Some(
                format!("https://{host}/{}", s.join("/"))
                    .trim_end_matches('/')
                    .to_string(),
            )
        }
        _ => None,
    }
}

fn is_locale_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 5
        && b[2] == b'-'
        && b[..2].iter().all(u8::is_ascii_alphabetic)
        && b[3..].iter().all(u8::is_ascii_alphabetic)
}

/// Strip tracking params (`utm_*`, `gh_src`, `ref`, `source`, `lever-*`, `fbclid`, `gclid`, ...),
/// normalize scheme/host/trailing slashes, and canonicalize common ATS URL shapes:
///
/// - `job-boards.greenhouse.io/{co}/jobs/{id}` & `boards.greenhouse.io/{co}/jobs/{id}` ->
///   `https://boards.greenhouse.io/{co}/jobs/{id}`
/// - `jobs.lever.co/{co}/{id}/apply` -> `https://jobs.lever.co/{co}/{id}`
/// - `jobs.ashbyhq.com/{co}/{id}/application` -> `https://jobs.ashbyhq.com/{co}/{id}`
///
/// Returns `(canonical_url, detected_ats)`. Empty / `N/A` input yields `("", None)`; input that
/// cannot be parsed as a URL is returned trimmed with no ATS.
pub fn canonicalize_url(raw_url: &str) -> (String, Option<String>) {
    let trimmed = raw_url.trim();
    if is_placeholder_text(trimmed) {
        return (String::new(), None);
    }
    let Some(url) = parse_url_lenient(trimmed) else {
        return (trimmed.to_string(), None);
    };

    let host = clean_host(&url);
    let segs = path_segments(&url);
    let mut query: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !is_tracking_param(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let ats = detect_ats(&host, &query);

    if let Some(ats_name) = ats {
        if let Some(canon) = canonicalize_ats(ats_name, &host, &segs, &query) {
            return (canon, Some(ats_name.to_string()));
        }
    }

    // Generic cleanup: https, no www, no trailing slash, sorted non-tracking params,
    // fragment kept only when it is a client-side route (`#/job/123`).
    let mut out = format!("https://{host}");
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    if !segs.is_empty() {
        out.push('/');
        out.push_str(&segs.join("/"));
    }
    if !query.is_empty() {
        query.sort();
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query.iter())
            .finish();
        out.push('?');
        out.push_str(&encoded);
    }
    if let Some(frag) = url.fragment() {
        if frag.starts_with('/') || frag.starts_with("!/") {
            out.push('#');
            out.push_str(frag);
        }
    }
    (out, ats.map(str::to_string))
}

/// True for aggregator redirect / listing URLs that are not the employer's own posting
/// (`simplify.jobs/jobs/click/...`, `applyguy.ai/...`, `jooble.org/desc/...`, `jooble.org/away/...`).
pub fn is_aggregator_url(url: &str) -> bool {
    let Some(parsed) = parse_url_lenient(url) else {
        return false;
    };
    let host = clean_host(&parsed);
    host_is(&host, "simplify.jobs")
        || host.starts_with("applyguy.")
        || host.contains(".applyguy.")
        || host_is(&host, "jooble.org")
}

const GENERIC_PATH_WORDS: &[&str] = &[
    "careers",
    "career",
    "jobs",
    "job",
    "join",
    "join-us",
    "joinus",
    "work-with-us",
    "open-positions",
    "open-roles",
    "openings",
    "positions",
    "opportunities",
    "about",
    "company",
    "team",
    "en",
    "en-us",
    "us",
    "search",
    "students",
    "university",
    "early-careers",
    "internships",
];

/// True when the (canonical) URL points at one specific job posting on an employer/ATS site,
/// i.e. it is safe to derive a stable posting ID from it. False for empty / `N/A`,
/// placeholder hosts, aggregator redirects, ATS board roots, and bare careers pages.
pub fn is_specific_job_url(url: &str) -> bool {
    let Some(parsed) = parse_url_lenient(url) else {
        return false;
    };
    let host = clean_host(&parsed);
    if is_placeholder_host(&host) || is_aggregator_url(url) {
        return false;
    }
    let segs = path_segments(&parsed);
    let has_query = parsed.query_pairs().any(|(k, _)| !is_tracking_param(&k));
    let has_route_fragment = parsed
        .fragment()
        .is_some_and(|f| (f.starts_with('/') || f.starts_with("!/")) && f.len() > 2);

    if host_is(&host, "greenhouse.io") {
        return (segs.len() >= 3 && segs[1] == "jobs")
            || (segs.len() >= 5 && segs[0] == "v1" && segs[3] == "jobs")
            || parsed.query_pairs().any(|(k, _)| k == "token");
    }
    if host_is(&host, "lever.co") || host == "jobs.ashbyhq.com" || host == "jobs.gem.com" {
        return segs.len() >= 2;
    }
    if host_is(&host, "myworkdayjobs.com") || host_is(&host, "myworkdaysite.com") {
        return segs
            .iter()
            .position(|s| s.eq_ignore_ascii_case("job"))
            .is_some_and(|i| i + 1 < segs.len());
    }

    if has_query || has_route_fragment {
        return true;
    }
    !segs.is_empty()
        && !segs
            .iter()
            .all(|s| GENERIC_PATH_WORDS.contains(&s.to_ascii_lowercase().as_str()))
}

/// Strip the optional location segment between `/job/` and the requisition slug on a canonical
/// Workday URL (`/{site}/job/{loc}/{slug}` -> `/{site}/job/{slug}`), preserving original casing.
fn workday_locationless_url(canon: &str) -> Option<String> {
    let parsed = Url::parse(canon).ok()?;
    let host = clean_host(&parsed);
    let mut segs = path_segments(&parsed);
    let job_idx = segs.iter().position(|s| s.eq_ignore_ascii_case("job"))?;
    if segs.len() > job_idx + 2 {
        let slug = segs.pop().unwrap();
        segs.truncate(job_idx + 1);
        segs.push(slug);
    }
    Some(format!("https://{host}/{}", segs.join("/")))
}

/// Canonical URL (host folded; path and query case-sensitive except on Workday, where site/path
/// casing varies across feeds and optional location segments are dropped) used for exact-match
/// comparisons, or `None` when the URL does not identify a specific job (empty, `N/A`,
/// placeholder, aggregator redirect, careers root).
pub fn url_match_key(raw_url: &str) -> Option<String> {
    let (canon, ats) = canonicalize_url(raw_url);
    if !is_specific_job_url(&canon) {
        return None;
    }
    // Workday URLs optionally include a location segment between `/job/` and the requisition slug
    // (e.g. `/job/Silver-Spring-Maryland/Role_R3002570`, `/job/Silver-Spring%2C-Maryland/Role_R3002570`,
    // and post-submit `/job/Role_R3002570`), and feeds disagree on site/path casing (`/External/`
    // vs `/external/`, `/BAH_Jobs/` vs `/bah_jobs/`). Drop the optional location segment and
    // case-fold the match key so all variants of the same Workday requisition match reliably
    // without colliding with sibling reqs or mutating the clickable canonical URL.
    if ats.as_deref() == Some("workday") {
        let noloc = workday_locationless_url(&canon).unwrap_or(canon);
        return Some(noloc.to_ascii_lowercase());
    }
    Some(canon)
}

/// Second-level public suffixes / shared hosting platforms where the registrable domain is
/// three labels long.
const MULTI_LABEL_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "ac.uk",
    "gov.uk",
    "me.uk",
    "com.au",
    "net.au",
    "org.au",
    "co.nz",
    "co.jp",
    "co.in",
    "co.kr",
    "co.za",
    "co.il",
    "com.br",
    "com.cn",
    "com.mx",
    "com.sg",
    "com.hk",
    "com.tr",
    "com.tw",
    "com.ar",
    "com.co",
    "github.io",
    "vercel.app",
    "netlify.app",
    "herokuapp.com",
    "pages.dev",
    "web.app",
    "fly.dev",
];

/// Parse a URL, bare domain, or email address and return the lowercase registrable host
/// without `www.` (`https://careers.Acme.com/jobs` -> `acme.com`, `acme.co.uk` stays).
pub fn extract_domain(url_or_domain: &str) -> Option<String> {
    let s = url_or_domain.trim();
    if is_placeholder_text(s) {
        return None;
    }
    let s = match s.rsplit_once('@') {
        Some((_, domain)) if !s.contains("://") => domain,
        _ => s,
    };
    let parsed = parse_url_lenient(s)?;
    let host = clean_host(&parsed);
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return Some(host);
    }
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    if labels.len() < 2 {
        return None;
    }
    let last_two = labels[labels.len() - 2..].join(".");
    let keep = if labels.len() >= 3 && MULTI_LABEL_SUFFIXES.contains(&last_two.as_str()) {
        3
    } else {
        2
    };
    Some(labels[labels.len() - keep..].join("."))
}

// ---------------------------------------------------------------------------
// IDs
// ---------------------------------------------------------------------------

fn hash16(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Deterministic 16-hex-char posting ID.
///
/// Uses `url|{canonical_url}` when the URL identifies one specific job on an employer/ATS
/// site; otherwise `key|{norm_company}|{norm_title}|{norm_primary_location}` (aggregator
/// redirects, `N/A`, placeholders and careers roots never become IDs).
pub fn compute_posting_id(company: &str, title: &str, primary_location: &str, url: &str) -> String {
    if let Some(url_key) = url_match_key(url) {
        return hash16(&format!("url|{url_key}"));
    }
    hash16(&format!(
        "key|{}|{}|{}",
        normalize_company(company),
        normalize_title(title),
        normalize_location(primary_location)
    ))
}

/// Upgrade IDs generated by earlier schemes:
/// - legacy Workday IDs computed before location-segment stripping and/or path case-folding;
/// - the old lowercased URL scheme (when `url` still resolves to a specific non-Workday URL);
/// - URL-hashed IDs on aggregator redirects (e.g. `jooble.org`, whose tracking params and
///   `/desc/` vs `/away/` prefix change on every request) into the stable `key|...` ID.
pub(crate) fn migrate_posting_id(
    id: &mut String,
    company: &str,
    title: &str,
    locations: &str,
    url: &str,
) {
    let (canon, ats) = canonicalize_url(url);
    if let Some(key) = url_match_key(url) {
        let target = hash16(&format!("url|{key}"));
        if *id == target {
            return;
        }
        if ats.as_deref() == Some("workday") {
            let mut legacy_keys = vec![canon.clone(), canon.to_lowercase()];
            if let Some(noloc) = workday_locationless_url(&canon) {
                legacy_keys.push(noloc);
            }
            if legacy_keys
                .iter()
                .any(|legacy| *id == hash16(&format!("url|{legacy}")))
            {
                *id = target;
            }
            return;
        }
        let legacy = key.to_lowercase();
        if key != legacy && *id == hash16(&format!("url|{legacy}")) {
            *id = target;
        }
        return;
    }
    if is_aggregator_url(url) {
        if !canon.is_empty()
            && (*id == hash16(&format!("url|{canon}"))
                || *id == hash16(&format!("url|{}", canon.to_lowercase())))
        {
            let primary_location = locations.split(';').next().unwrap_or("").trim();
            *id = compute_posting_id(company, title, primary_location, url);
        }
    }
}

/// Deterministic 16-hex-char lead ID from `lead|{norm_company}` (or the website's domain when
/// the company name is blank).
pub fn compute_lead_id(company: &str, website: &str) -> String {
    let norm = normalize_company(company);
    let key = if norm.is_empty() {
        extract_domain(website).unwrap_or_default()
    } else {
        norm
    };
    hash16(&format!("lead|{key}"))
}

// ---------------------------------------------------------------------------
// Locations / remote
// ---------------------------------------------------------------------------

static REMOTE_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(remote|work[- ]from[- ]home|wfh|anywhere)\b"));
static NEGATED_REMOTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(not(\s+a)?|no|non)[- ]?(remote|work[- ]from[- ]home|wfh)\b")
});
static DISTRIBUTED_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bdistributed\b(\W+(\w+))?"));
static REMOTE_SENSING_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bremote sensing\b"));

/// `distributed` means remote in a location ("Distributed - US") but in a title it usually
/// means the tech ("Distributed Systems Engineer Intern"), so titles only count it when it is
/// not followed by a systems/computing noun.
fn title_says_distributed_team(title: &str) -> bool {
    const TECH_NOUNS: &[&str] = &[
        "system",
        "systems",
        "computing",
        "compute",
        "data",
        "database",
        "databases",
        "storage",
        "infrastructure",
        "infra",
        "ledger",
        "training",
        "inference",
        "algorithms",
        "tracing",
    ];
    DISTRIBUTED_RE.captures_iter(title).any(|caps| {
        caps.get(2)
            .map(|next| !TECH_NOUNS.contains(&next.as_str().to_ascii_lowercase().as_str()))
            .unwrap_or(true)
    })
}

/// Remote if explicitly flagged, or any location / the title mentions `remote`,
/// `work from home`, `wfh`, `distributed`, or `anywhere` (ignoring negated phrases such as
/// `"not remote"`, `"non-remote"`, `"no remote"`, `"no wfh"`).
pub fn detect_remote(locations: &[String], title: &str, explicit_remote: Option<bool>) -> bool {
    if explicit_remote == Some(true) {
        return true;
    }
    let location_hit = locations.iter().any(|l| {
        let cleaned = NEGATED_REMOTE_RE.replace_all(l, " ");
        REMOTE_RE.is_match(&cleaned) || DISTRIBUTED_RE.is_match(&cleaned)
    });
    if location_hit {
        return true;
    }
    let title_no_sensing = REMOTE_SENSING_RE.replace_all(title, " ");
    let title_clean = NEGATED_REMOTE_RE.replace_all(&title_no_sensing, " ");
    REMOTE_RE.is_match(&title_clean) || title_says_distributed_team(&title_clean)
}

/// Clean, deduplicate case-insensitively (first spelling wins), drop `N/A`-style
/// placeholders, and join with `"; "`. Entries already joined with `;` are split first.
pub fn normalize_location_list(locations: &[String]) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for entry in locations {
        for part in entry.split([';', '\n']) {
            let cleaned = part
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim_matches(|c: char| c == ',' || c == '|' || c == '-' || c.is_whitespace())
                .to_string();
            if cleaned.is_empty() || is_placeholder_text(&cleaned) {
                continue;
            }
            if seen.insert(cleaned.to_lowercase()) {
                out.push(cleaned);
            }
        }
    }
    out.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_strips_legal_suffixes_and_punctuation() {
        assert_eq!(normalize_company("Acme, Inc."), "acme");
        assert_eq!(normalize_company("ACME INC"), "acme");
        assert_eq!(normalize_company("Acme Corp."), "acme");
        assert_eq!(normalize_company("Acme Corporation"), "acme");
        assert_eq!(normalize_company("Foo Co., Ltd."), "foo");
        assert_eq!(normalize_company("Foo Holdings L.L.C."), "foo holdings");
        assert_eq!(normalize_company("Bar GmbH"), "bar");
        assert_eq!(normalize_company("Baz PLC"), "baz");
        assert_eq!(normalize_company("  Widget   Limited "), "widget");
        assert_eq!(
            normalize_company("J.P. Morgan Chase & Co."),
            "jp morgan chase"
        );
        assert_eq!(normalize_company("Macy's"), "macys");
    }

    #[test]
    fn company_keeps_distinguishing_words() {
        assert_eq!(normalize_company("Scale Labs"), "scale labs");
        assert_ne!(normalize_company("Scale Labs"), normalize_company("Scale"));
        assert_eq!(
            normalize_company("Palantir Technologies"),
            "palantir technologies"
        );
        // A company literally named "Co" is never emptied.
        assert_eq!(normalize_company("Co"), "co");
        assert_eq!(company_match_key("Scale AI"), company_match_key("ScaleAI"));
        assert_eq!(
            company_match_key("Character.AI"),
            company_match_key("Character AI")
        );
    }

    #[test]
    fn alias_expansion_is_whole_word_and_case_insensitive() {
        assert_eq!(
            expand_title_aliases("SWE Intern"),
            "software engineer Intern"
        );
        assert_eq!(expand_title_aliases("swe"), "software engineer");
        assert_eq!(
            expand_title_aliases("SDE Intern"),
            "software development engineer Intern"
        );
        assert_eq!(expand_title_aliases("FDE"), "forward deployed engineer");
        assert_eq!(
            expand_title_aliases("Full-Stack Eng"),
            "full stack engineer"
        );
        assert_eq!(
            expand_title_aliases("Fullstack Dev"),
            "full stack developer"
        );
        assert_eq!(expand_title_aliases("FE/BE"), "frontend/backend");
        assert_eq!(expand_title_aliases("Front-End"), "frontend");
        assert_eq!(expand_title_aliases("ML Engr"), "machine learning engineer");
        assert_eq!(expand_title_aliases("SRE"), "site reliability engineer");
        assert_eq!(expand_title_aliases("SW Intern"), "software Intern");
        assert_eq!(
            expand_title_aliases("Software Engineering Intern"),
            "software engineer Intern"
        );
        assert_eq!(expand_title_aliases("DevOps Intern"), "devops Intern");
        assert_eq!(expand_title_aliases("Dev Ops"), "devops");
        // Substrings are never expanded.
        assert_eq!(expand_title_aliases("SDET Intern"), "SDET Intern");
        assert_eq!(expand_title_aliases("Engineering"), "Engineering");
        assert_eq!(expand_title_aliases("Developer"), "Developer");
    }

    #[test]
    fn title_normalization_strips_boilerplate_and_matches_aliases() {
        let canonical = "software engineer";
        assert_eq!(
            normalize_title("Software Engineer Intern - Summer 2027"),
            canonical
        );
        assert_eq!(normalize_title("SWE Intern (Summer '27)"), canonical);
        assert_eq!(
            normalize_title("Software Engineering Internship, Fall 2027"),
            canonical
        );
        assert_eq!(normalize_title("Software Engineer Co-op (USA)"), canonical);
        assert_eq!(
            normalize_title("Software Engineer, Undergraduate University Intern"),
            canonical
        );
        assert_eq!(
            normalize_title("Full-Stack Engineer Intern"),
            "full stack engineer"
        );
        assert_eq!(
            normalize_title("FDE Intern 2027"),
            "forward deployed engineer"
        );
        assert_eq!(normalize_title("Data Engineering Intern"), "data engineer");
        assert_eq!(
            normalize_title("Software Engineer Intern (Bachelor's) - Remote"),
            canonical
        );
        assert_eq!(
            normalize_title("Software Engineer Intern, BS/MS"),
            canonical
        );
        assert_eq!(
            normalize_title("Early Careers Software Engineering Intern"),
            canonical
        );
        assert_eq!(
            normalize_title("Software Engineer Intern (Summer or Winter)"),
            canonical
        );
        assert_eq!(
            normalize_title("Software Engineer Intern - On-site"),
            canonical
        );
        assert_eq!(
            normalize_title("Student Software Engineering Program"),
            canonical
        );
        assert_eq!(
            normalize_title("Site Reliability Engineer Intern"),
            "site reliability engineer"
        );
        // Pure boilerplate falls back instead of producing an empty key.
        assert_eq!(normalize_title("Intern"), "intern");
        assert_eq!(normalize_title("Summer 2027 Intern"), "summer 2027 intern");
    }

    #[test]
    fn title_match_key_is_order_insensitive_and_drops_company_prefix() {
        let swe = title_match_key("Acme", "Software Engineer Intern");
        assert_eq!(
            swe,
            title_match_key("Acme", "2027 Summer Intern: Engineering - Software")
        );
        assert_eq!(
            swe,
            title_match_key(
                "NVIDIA Corporation",
                "NVIDIA 2027 Internships: Software Engineering"
            )
        );
        assert_eq!(
            title_match_key("Acme", "Software Engineer Intern BS/MS"),
            title_match_key("Acme", "2027 Summer Intern, BS/MS, Software Engineer")
        );
        // Company words elsewhere in the title are kept ("Scale AI" / "AI Engineer").
        assert_eq!(
            title_match_key("Scale AI", "AI Engineer Intern"),
            "ai engineer"
        );
        assert_ne!(swe, title_match_key("Acme", "Data Engineer Intern"));
        // A title that is only the company name is not emptied.
        assert_eq!(title_match_key("Acme", "Acme Intern"), "acme");
    }

    #[test]
    fn canonicalizes_greenhouse_lever_ashby() {
        let gh1 = canonicalize_url(
            "https://job-boards.greenhouse.io/acme/jobs/12345?gh_src=abc&utm_source=simplify",
        );
        let gh2 = canonicalize_url("http://boards.greenhouse.io/acme/jobs/12345/");
        let gh3 =
            canonicalize_url("https://boards.greenhouse.io/embed/job_app?for=acme&token=12345");
        assert_eq!(gh1.0, "https://boards.greenhouse.io/acme/jobs/12345");
        assert_eq!(gh1, gh2);
        assert_eq!(gh1, gh3);
        assert_eq!(gh1.1.as_deref(), Some("greenhouse"));

        let lever = canonicalize_url("https://jobs.lever.co/acme/0b1c2d3e-aaaa-bbbb-cccc-1234567890ab/apply?lever-source=Simplify");
        assert_eq!(
            lever.0,
            "https://jobs.lever.co/acme/0b1c2d3e-aaaa-bbbb-cccc-1234567890ab"
        );
        assert_eq!(lever.1.as_deref(), Some("lever"));

        let ashby = canonicalize_url("jobs.ashbyhq.com/acme/1111-2222/application?utm_campaign=x");
        assert_eq!(ashby.0, "https://jobs.ashbyhq.com/acme/1111-2222");
        assert_eq!(ashby.1.as_deref(), Some("ashby"));
    }

    #[test]
    fn canonicalizes_workday_and_detects_other_ats() {
        let a = canonicalize_url("https://adobe.wd5.myworkdayjobs.com/en-US/external_experienced/job/San-Jose/Software-Engineer-Intern_R123/apply?source=LinkedIn");
        let b = canonicalize_url("https://adobe.wd5.myworkdayjobs.com/external_experienced/job/San-Jose/Software-Engineer-Intern_R123");
        assert_eq!(a, b);
        assert_eq!(a.1.as_deref(), Some("workday"));

        // Workday match keys normalize across optional/encoded location segments and site/path
        // casing while keeping req IDs distinct and preserving display URL casing.
        let k_listing = url_match_key("https://trinzic.wd115.myworkdayjobs.com/Trinzic_Careers/job/Silver-Spring-Maryland/Software-Application-Developer-Intern_R3002570");
        let k_encoded = url_match_key("https://trinzic.wd115.myworkdayjobs.com/en-US/Trinzic_Careers/job/Silver-Spring%2C-Maryland/Software-Application-Developer-Intern_R3002570/apply/applyManually");
        let k_post_submit = url_match_key("https://trinzic.wd115.myworkdayjobs.com/en-US/Trinzic_Careers/job/Software-Application-Developer-Intern_R3002570");
        let k_lower_site = url_match_key("https://trinzic.wd115.myworkdayjobs.com/trinzic_careers/Job/Software-Application-Developer-Intern_r3002570");
        let k_sibling = url_match_key("https://trinzic.wd115.myworkdayjobs.com/Trinzic_Careers/job/Remote---US/Software-Application-Developer-Intern_R3002568");
        assert_eq!(k_listing, k_encoded);
        assert_eq!(k_listing, k_post_submit);
        assert_eq!(k_listing, k_lower_site);
        assert_ne!(k_listing, k_sibling);

        let geico_upper = "https://geico.wd1.myworkdayjobs.com/External/job/Bethesda-MD/TDP-Software-and-AI-Internship_R0067024";
        let geico_lower = "https://geico.wd1.myworkdayjobs.com/external/job/Bethesda-MD/TDP-Software-and-AI-Internship_R0067024";
        assert_eq!(url_match_key(geico_upper), url_match_key(geico_lower));
        assert_eq!(
            compute_posting_id("GEICO", "TDP Software and AI Intern", "Palo Alto, CA", geico_upper),
            compute_posting_id("Geico", "TDP Software and AI Internship", "Bethesda, MD", geico_lower)
        );
        // Display canonical URL keeps original casing for Workday links.
        assert_eq!(canonicalize_url(geico_upper).0, geico_upper);

        assert_eq!(
            canonicalize_url(
                "https://jobs.smartrecruiters.com/Acme/7434-software-engineer-intern?trid=x"
            )
            .1
            .as_deref(),
            Some("smartrecruiters")
        );
        assert_eq!(
            canonicalize_url("https://ats.rippling.com/acme/jobs/abc-123")
                .1
                .as_deref(),
            Some("rippling")
        );
        assert_eq!(
            canonicalize_url("https://jobs.gem.com/acme/abc")
                .1
                .as_deref(),
            Some("gem")
        );
        assert_eq!(
            canonicalize_url("https://careers-acme.icims.com/jobs/1234/swe-intern/job?in_iframe=1")
                .1
                .as_deref(),
            Some("icims")
        );
        assert_eq!(
            canonicalize_url("https://jobs.jobvite.com/acme/job/oAbc")
                .1
                .as_deref(),
            Some("jobvite")
        );
        assert_eq!(
            canonicalize_url("https://apply.workable.com/acme/j/ABC123/")
                .1
                .as_deref(),
            Some("workable")
        );
        assert_eq!(
            canonicalize_url("https://acme.bamboohr.com/careers/42")
                .1
                .as_deref(),
            Some("bamboohr")
        );
        assert_eq!(
            canonicalize_url("https://acme.eightfold.ai/careers?pid=99")
                .1
                .as_deref(),
            Some("eightfold")
        );
    }

    #[test]
    fn generic_urls_keep_job_ids_and_drop_tracking() {
        let (u, ats) = canonicalize_url(
            "https://www.Acme.com/careers/?gh_jid=4567&utm_medium=x&ref=simplify#apply",
        );
        assert_eq!(u, "https://acme.com/careers?gh_jid=4567");
        assert_eq!(ats.as_deref(), Some("greenhouse"));

        let (u, _) = canonicalize_url("https://acme.com/careers?ashby_jid=abc&source=foo");
        assert_eq!(u, "https://acme.com/careers?ashby_jid=abc");

        let (u, _) = canonicalize_url("https://acme.com/careers#/job/123");
        assert_eq!(u, "https://acme.com/careers#/job/123");

        assert_eq!(canonicalize_url("  "), (String::new(), None));
        assert_eq!(canonicalize_url("N/A"), (String::new(), None));
    }

    #[test]
    fn specific_job_url_detection() {
        assert!(is_specific_job_url(
            "https://boards.greenhouse.io/acme/jobs/1"
        ));
        assert!(!is_specific_job_url("https://boards.greenhouse.io/acme"));
        assert!(!is_specific_job_url("https://jobs.lever.co/acme"));
        assert!(is_specific_job_url("https://jobs.lever.co/acme/abc"));
        assert!(!is_specific_job_url("https://example.com/"));
        assert!(!is_specific_job_url(
            "https://simplify.jobs/jobs/click/0b1c2d3e-aaaa"
        ));
        assert!(!is_specific_job_url("https://applyguy.ai/job/123"));
        assert!(!is_specific_job_url("https://acme.com"));
        assert!(!is_specific_job_url("https://acme.com/careers"));
        assert!(!is_specific_job_url("https://acme.com/en-us/careers/jobs/"));
        assert!(is_specific_job_url(
            "https://acme.com/careers/software-engineer-intern"
        ));
        assert!(is_specific_job_url("https://acme.com/careers?gh_jid=1"));
        assert!(!is_specific_job_url("N/A"));
        assert!(!is_specific_job_url(""));
    }

    #[test]
    fn extracts_registrable_domain() {
        assert_eq!(
            extract_domain("https://www.Acme.com/careers").as_deref(),
            Some("acme.com")
        );
        assert_eq!(
            extract_domain("careers.acme.com").as_deref(),
            Some("acme.com")
        );
        assert_eq!(extract_domain("acme.io").as_deref(), Some("acme.io"));
        assert_eq!(
            extract_domain("https://jobs.acme.co.uk/x").as_deref(),
            Some("acme.co.uk")
        );
        assert_eq!(
            extract_domain("founder@Acme.AI").as_deref(),
            Some("acme.ai")
        );
        assert_eq!(
            extract_domain("acme.github.io").as_deref(),
            Some("acme.github.io")
        );
        assert_eq!(extract_domain("N/A"), None);
        assert_eq!(extract_domain(""), None);
        assert_eq!(extract_domain("localhost"), None);
    }

    #[test]
    fn posting_ids_are_stable_and_url_aware() {
        let a = compute_posting_id(
            "Acme",
            "SWE Intern",
            "SF",
            "https://job-boards.greenhouse.io/acme/jobs/1?gh_src=x",
        );
        let b = compute_posting_id(
            "Acme, Inc.",
            "Software Engineer Intern",
            "New York",
            "https://boards.greenhouse.io/acme/jobs/1",
        );
        assert_eq!(
            a, b,
            "same ATS job must hash identically regardless of URL shape"
        );
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));

        let other_job = compute_posting_id(
            "Acme",
            "SWE Intern",
            "SF",
            "https://boards.greenhouse.io/acme/jobs/2",
        );
        assert_ne!(a, other_job);

        // Redirects, placeholders, N/A and board roots fall back to company|title|location.
        let key_based = compute_posting_id(
            "Acme Inc",
            "Software Engineer Intern, Summer 2027",
            "San Francisco, CA",
            "",
        );
        for url in [
            "https://simplify.jobs/jobs/click/0b1c2d3e",
            "https://jooble.org/desc/-3799266779606168498?aq=111&bscr=494.6&jobAge=15",
            "https://jooble.org/away/-3799266779606168498?aq=999&bscr=498.2&jobAge=18",
            "https://example.com/",
            "N/A",
            "https://acme.com/careers",
            "https://boards.greenhouse.io/acme",
        ] {
            assert_eq!(
                compute_posting_id("ACME", "SWE Intern", "San Francisco, CA", url),
                key_based,
                "{url}"
            );
        }
        assert_ne!(
            key_based,
            compute_posting_id("ACME", "SWE Intern", "Austin, TX", "")
        );
    }

    #[test]
    fn lead_ids_use_company_or_domain() {
        assert_eq!(
            compute_lead_id("Acme, Inc.", "https://acme.com"),
            compute_lead_id("ACME", "")
        );
        assert_eq!(
            compute_lead_id("", "https://www.acme.com/about"),
            compute_lead_id(" ", "acme.com")
        );
        assert_ne!(
            compute_lead_id("", "acme.com"),
            compute_lead_id("", "other.com")
        );
        assert_eq!(compute_lead_id("Acme", "").len(), 16);
    }

    #[test]
    fn remote_detection() {
        let locs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(detect_remote(&[], "SWE Intern", Some(true)));
        assert!(detect_remote(
            &locs(&["Remote in USA"]),
            "SWE Intern",
            Some(false)
        ));
        assert!(detect_remote(
            &locs(&["NYC", "Work From Home"]),
            "SWE Intern",
            None
        ));
        assert!(detect_remote(&locs(&["WFH"]), "SWE Intern", None));
        assert!(detect_remote(&locs(&["Distributed"]), "SWE Intern", None));
        assert!(detect_remote(&locs(&["Anywhere"]), "SWE Intern", None));
        assert!(detect_remote(
            &[],
            "Software Engineer Intern (Remote)",
            None
        ));
        assert!(!detect_remote(
            &locs(&["San Francisco, CA"]),
            "SWE Intern",
            None
        ));
        assert!(!detect_remote(
            &locs(&["Seattle, WA"]),
            "Distributed Systems Engineer Intern",
            None
        ));
        assert!(!detect_remote(&[], "Remote Sensing Software Intern", None));
        assert!(!detect_remote(
            &locs(&["San Francisco, CA"]),
            "Software Engineer Intern (on-site - not remote)",
            None
        ));
        assert!(!detect_remote(
            &locs(&["San Francisco, CA"]),
            "Software Engineer Intern (Non-Remote)",
            None
        ));
        assert!(!detect_remote(
            &locs(&["San Francisco, CA"]),
            "Software Engineer Intern - On-site, No Remote",
            None
        ));
        assert!(!detect_remote(
            &locs(&["San Francisco, CA"]),
            "Software Engineer Intern (Not a Remote Role)",
            None
        ));
        assert!(!detect_remote(
            &locs(&["San Francisco, CA (Not Remote)"]),
            "SWE Intern",
            None
        ));
        assert!(!detect_remote(
            &locs(&["Chicago, IL - No WFH"]),
            "SWE Intern",
            None
        ));
        assert!(detect_remote(
            &locs(&["San Francisco, CA"]),
            "Software Engineer Intern (Remote, not on-site)",
            None
        ));
    }

    #[test]
    fn location_list_cleanup() {
        let input = vec![
            "San Francisco, CA".to_string(),
            "  san francisco,  ca ".to_string(),
            "N/A".to_string(),
            "".to_string(),
            "New York, NY; Remote".to_string(),
            "London, UK".to_string(),
        ];
        assert_eq!(
            normalize_location_list(&input),
            "San Francisco, CA; New York, NY; Remote; London, UK"
        );
        assert_eq!(normalize_location_list(&[]), "");
    }
}
