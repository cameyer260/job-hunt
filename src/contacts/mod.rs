//! Free-first contact enrichment waterfall (works for YC and non-YC startups).
//!
//! Order: already-captured lead data → YC/WaaS pages → company website crawl → GitHub org →
//! Hunter (pattern verify / domain search) → Apollo people search. Paid-tier steps only run
//! when an API key is configured and something is still missing. Lead fields are only ever
//! filled when empty — never clobbered.

pub mod apollo;
pub mod github_email;
pub mod hunter;
pub mod site_crawler;

use crate::ai::LlmRunner;
use crate::config::{AiStageConfig, Config};
use crate::http::HttpClient;
use crate::models::{normalize_outreach_channel, ContactCandidate, OutreachLead, CHANNEL_COMPANY};
use crate::sources::yc;
use regex::Regex;
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Default, Serialize)]
pub struct EnrichResult {
    pub updated: bool,
    pub contacts_found: Vec<ContactCandidate>,
    pub steps_run: Vec<String>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Shared helpers (used by site_crawler / github_email / hunter / apollo / brief)
// ---------------------------------------------------------------------------------------------

/// Coarse role classes used to pick the right outreach target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RoleClass {
    Cto,
    Founder,
    Ceo,
    EngLeader,
    EngManager,
    Engineer,
    Other,
}

fn re(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid static regex"))
}

/// Classify a free-text job title. Word-boundary aware (so "Director" is not "CTO").
pub fn classify_title(title: &str) -> RoleClass {
    static CTO: OnceLock<Regex> = OnceLock::new();
    static FOUNDER: OnceLock<Regex> = OnceLock::new();
    static CEO: OnceLock<Regex> = OnceLock::new();
    static ENG_LEADER: OnceLock<Regex> = OnceLock::new();
    static ENG_MANAGER: OnceLock<Regex> = OnceLock::new();
    static ENGINEER: OnceLock<Regex> = OnceLock::new();
    static NON_OPERATOR: OnceLock<Regex> = OnceLock::new();

    let t = title.to_lowercase();
    if t.trim().is_empty() {
        return RoleClass::Other;
    }
    if re(
        r"\b(investor|advisor|adviser|board member|board of directors|partner at)\b",
        &NON_OPERATOR,
    )
    .is_match(&t)
        && !t.contains("founder")
    {
        return RoleClass::Other;
    }
    if re(r"\bcto\b|chief technology|chief technical", &CTO).is_match(&t) {
        return RoleClass::Cto;
    }
    if re(r"\b(co-?founder|founder|founding team)\b", &FOUNDER).is_match(&t) {
        return RoleClass::Founder;
    }
    if re(r"\bceo\b|chief executive", &CEO).is_match(&t) {
        return RoleClass::Ceo;
    }
    if re(
        r"\b(vp|svp|evp|vice president|head|director)\b[\w\s,&/-]{0,24}\b(eng(ineering)?|security|cybersecurity|infosec|solutions|infrastructure|infra|platform|cloud|devops|data|enterprise systems?)\b|\b(vpe|ciso)\b|chief information security|chief security officer",
        &ENG_LEADER,
    )
    .is_match(&t)
    {
        return RoleClass::EngLeader;
    }
    if re(r"\beng(ineering)? (manager|lead)\b|\bem\b", &ENG_MANAGER).is_match(&t) {
        return RoleClass::EngManager;
    }
    if re(r"\b(engineer|developer|swe)\b", &ENGINEER).is_match(&t) {
        return RoleClass::Engineer;
    }
    RoleClass::Other
}

/// Generic priority for sorting API results: founders/CEO/CTO first, then eng leadership,
/// eng managers, engineers, everyone else.
pub fn title_priority(title: &str) -> u8 {
    match classify_title(title) {
        RoleClass::Cto | RoleClass::Founder | RoleClass::Ceo => 0,
        RoleClass::EngLeader => 1,
        RoleClass::EngManager => 2,
        RoleClass::Engineer => 3,
        RoleClass::Other => 4,
    }
}

/// Target tier for a contact given company size (lower is better).
/// 10–25 people → Founder/CTO; 25–150 → VP/Head of Eng / Eng Manager / CTO (PRD Section 6).
fn target_tier(class: RoleClass, team_size: Option<u32>) -> u8 {
    let larger_team = matches!(team_size, Some(n) if n > 25);
    if larger_team {
        match class {
            RoleClass::EngLeader => 0,
            RoleClass::Cto | RoleClass::EngManager => 1,
            RoleClass::Founder => 2,
            RoleClass::Ceo => 3,
            RoleClass::Engineer => 4,
            RoleClass::Other => 5,
        }
    } else {
        match class {
            RoleClass::Cto => 0,
            RoleClass::Founder | RoleClass::Ceo => 1,
            RoleClass::EngLeader => 2,
            RoleClass::EngManager => 3,
            RoleClass::Engineer => 4,
            RoleClass::Other => 5,
        }
    }
}

/// Target tier at an established company (`channel = "company"`; lower is better):
/// 0 engineering / software development managers, 1 directors or heads of engineering,
/// 2 campus / university recruiters, 3 technical recruiters, 4 other recruiters, then
/// technology executives and engineering leads (5), engineers (6), founders / CEO (7), other (8).
pub fn company_contact_tier(title: &str) -> u8 {
    static NON_OPERATOR: OnceLock<Regex> = OnceLock::new();
    static RECRUITING: OnceLock<Regex> = OnceLock::new();
    static MANAGER: OnceLock<Regex> = OnceLock::new();
    static DIRECTOR: OnceLock<Regex> = OnceLock::new();
    static CAMPUS_RECRUITER: OnceLock<Regex> = OnceLock::new();
    static TECH_RECRUITER: OnceLock<Regex> = OnceLock::new();
    static TECH_EXEC: OnceLock<Regex> = OnceLock::new();

    let t = title.to_lowercase();
    if t.trim().is_empty()
        || re(
            r"\b(investor|advisor|adviser|board member|board of directors|board director|partner at)\b",
            &NON_OPERATOR,
        )
        .is_match(&t)
    {
        return 8;
    }
    // "Technical Recruiting Manager" is a recruiter, not an engineering manager.
    let recruiting = re(r"\b(recruit\w*|sourcer|talent)\b", &RECRUITING).is_match(&t);
    if !recruiting
        && re(
            r"\b(eng(ineering)?|software|software development|application development|applications development|platform|infrastructure|cloud|devops|sre|it)\s+manager\b|\bmanager,?\s+(of\s+)?(software|eng(ineering)?|application development|platform engineering|infrastructure|cloud)\b|\b(sdm|em)\b",
            &MANAGER,
        )
        .is_match(&t)
    {
        return 0;
    }
    if !recruiting
        && re(
            r"\b(director|head),?\s+(of\s+)?(software\s+|platform\s+|cloud\s+)?(eng(ineering)?|software|technology|platform|infrastructure|cloud|devops|it|information technology|cybersecurity|security engineering)\b|\beng(ineering)?\s+director\b",
            &DIRECTOR,
        )
        .is_match(&t)
    {
        return 1;
    }
    if recruiting {
        let campus = re(
            r"\b(campus|university|college|early[- ]career|early talent|emerging talent|intern(ship)?s?|student|new grad)\b[\w\s,&/-]{0,30}\b(recruit\w*|talent|relations|sourcer)\b|\b(recruit\w*|talent|sourcer)\b[\w\s,&/-]{0,30}\b(campus|university|college|early[- ]career|early talent|emerging talent|intern(ship)?s?|student)\b",
            &CAMPUS_RECRUITER,
        );
        if campus.is_match(&t) {
            return 2;
        }
        let technical = re(
            r"\b(technical|tech|technology|engineering|software|it)\b[\w\s,&/-]{0,30}\b(recruit\w*|sourcer|talent)\b|\b(recruit\w*|sourcer|talent)\b[\w\s,&/-]{0,30}\b(technical|tech|technology|engineering|software)\b",
            &TECH_RECRUITER,
        );
        return if technical.is_match(&t) { 3 } else { 4 };
    }
    match classify_title(&t) {
        RoleClass::EngLeader | RoleClass::EngManager | RoleClass::Cto => 5,
        RoleClass::Engineer => 6,
        RoleClass::Founder | RoleClass::Ceo => 7,
        RoleClass::Other
            if re(r"\bcio\b|chief (information|digital) officer", &TECH_EXEC).is_match(&t) =>
        {
            5
        }
        RoleClass::Other => 8,
    }
}

/// Target tier for a contact on a lead's outreach channel (lower is better): established
/// companies use [`company_contact_tier`], startups the team-size tiers.
pub fn contact_tier(title: &str, team_size: Option<u32>, channel: &str) -> u8 {
    if normalize_outreach_channel(channel) == CHANNEL_COMPANY {
        company_contact_tier(title)
    } else {
        target_tier(classify_title(title), team_size)
    }
}

/// Parse a team-size cell like `25`, `11-50`, or `~40 employees` (ranges use their midpoint).
pub fn parse_team_size(raw: &str) -> Option<u32> {
    let nums: Vec<u32> = raw
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect();
    match nums.as_slice() {
        [] => None,
        [n] => Some(*n),
        [a, b, ..] => Some((a + b) / 2),
    }
}

/// Fold common Latin accented characters to ASCII (no external Unicode tables needed).
pub fn fold_to_ascii(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let rep = match ch.to_lowercase().next().unwrap_or(ch) {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'æ' => "ae",
            'ç' | 'ć' | 'č' | 'ĉ' | 'ċ' => "c",
            'ď' | 'đ' | 'ð' => "d",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
            'ğ' | 'ĝ' | 'ġ' | 'ģ' => "g",
            'ĥ' | 'ħ' => "h",
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
            'ĵ' => "j",
            'ķ' => "k",
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
            'ñ' | 'ń' | 'ņ' | 'ň' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
            'œ' => "oe",
            'ŕ' | 'ŗ' | 'ř' => "r",
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
            'ß' => "ss",
            'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
            'þ' => "th",
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
            'ŵ' => "w",
            'ý' | 'ÿ' | 'ŷ' => "y",
            'ź' | 'ż' | 'ž' => "z",
            '’' | '‘' => "'",
            '‐' | '‑' | '–' | '—' => "-",
            _ => "",
        };
        if ch.is_uppercase() && !rep.is_empty() {
            out.push_str(&rep.to_uppercase());
        } else {
            out.push_str(rep);
        }
    }
    out
}

const NAME_AFFIXES: &[&str] = &[
    "dr", "mr", "mrs", "ms", "mx", "prof", "jr", "sr", "ii", "iii", "iv", "phd", "md", "mba",
];

/// Lowercase ASCII name tokens with honorifics/suffixes and parenthesized nicknames removed.
/// `"Dr. José O'Brien-Smith (Joe), PhD"` → `["jose", "obriensmith"]`.
pub fn name_tokens(full_name: &str) -> Vec<String> {
    let mut cleaned = String::new();
    let mut depth = 0usize;
    for ch in full_name.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => cleaned.push(ch),
            _ => {}
        }
    }
    fold_to_ascii(&cleaned)
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|tok| {
            tok.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|tok| !tok.is_empty() && !NAME_AFFIXES.contains(&tok.as_str()))
        .collect()
}

/// Same person? First + last tokens must agree (middle names/initials ignored).
pub fn names_match(a: &str, b: &str) -> bool {
    let (ta, tb) = (name_tokens(a), name_tokens(b));
    match (ta.as_slice(), tb.as_slice()) {
        ([], _) | (_, []) => false,
        ([x], [y]) => x == y,
        ([_], _) | (_, [_]) => false,
        (xa, xb) => xa.first() == xb.first() && xa.last() == xb.last(),
    }
}

/// `https://www.Acme.ai/about` → `acme.ai`. Accepts bare domains too.
pub fn domain_from_website(website: &str) -> Option<String> {
    let w = website.trim();
    if w.is_empty() {
        return None;
    }
    let with_scheme = if w.contains("://") {
        w.to_string()
    } else {
        format!("https://{w}")
    };
    let parsed = url::Url::parse(&with_scheme).ok()?;
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// Does `email` belong to `domain` (or one of its subdomains)?
pub fn email_matches_domain(email: &str, domain: &str) -> bool {
    let Some((_, email_domain)) = email.trim().rsplit_once('@') else {
        return false;
    };
    let ed = email_domain.to_ascii_lowercase();
    let d = domain.trim().to_ascii_lowercase();
    !d.is_empty() && (ed == d || ed.ends_with(&format!(".{d}")))
}

/// Never useful for outreach.
pub fn is_noreply_mailbox(email: &str) -> bool {
    let e = email.to_ascii_lowercase();
    let local = e.split('@').next().unwrap_or("");
    e.contains("noreply")
        || e.contains("no-reply")
        || e.contains("donotreply")
        || e.contains("do-not-reply")
        || matches!(
            local,
            "privacy" | "legal" | "abuse" | "dmca" | "unsubscribe" | "postmaster" | "mailer-daemon"
        )
}

/// Shared role mailboxes (fallback only when no personal email exists).
pub fn is_generic_mailbox(email: &str) -> bool {
    let local = email.split('@').next().unwrap_or("").to_ascii_lowercase();
    is_noreply_mailbox(email)
        || matches!(
            local.as_str(),
            "support"
                | "press"
                | "info"
                | "hello"
                | "hi"
                | "contact"
                | "help"
                | "team"
                | "careers"
                | "jobs"
                | "hiring"
                | "recruiting"
                | "hr"
                | "sales"
                | "security"
                | "admin"
                | "billing"
                | "marketing"
                | "media"
                | "partners"
                | "partnerships"
                | "feedback"
                | "office"
                | "general"
                | "inquiries"
                | "enquiries"
                | "community"
                | "investors"
                | "ir"
                | "compliance"
                | "accounts"
                | "ops"
                | "webmaster"
        )
}

/// Normalize a LinkedIn profile/company URL to `https://www.linkedin.com/{in|company}/{slug}`.
pub fn normalize_linkedin_url(raw: &str) -> Option<String> {
    let r = raw.trim();
    if r.is_empty() {
        return None;
    }
    let with_scheme = if r.contains("://") {
        r.to_string()
    } else {
        format!("https://{r}")
    };
    let parsed = url::Url::parse(&with_scheme).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !(host == "linkedin.com" || host.ends_with(".linkedin.com")) {
        return None;
    }
    let mut segs = parsed.path_segments()?.filter(|s| !s.is_empty());
    let kind = segs.next()?.to_ascii_lowercase();
    let slug = segs.next()?;
    if !matches!(kind.as_str(), "in" | "company" | "school") || slug.is_empty() {
        return None;
    }
    Some(format!("https://www.linkedin.com/{kind}/{slug}"))
}

pub fn is_person_linkedin(url: &str) -> bool {
    url.contains("linkedin.com/in/")
}

/// Normalize an X/Twitter handle or URL to `https://x.com/{handle}`; rejects share/intent links.
pub fn normalize_x_url(raw: &str) -> Option<String> {
    const RESERVED: &[&str] = &[
        "intent",
        "share",
        "home",
        "search",
        "hashtag",
        "i",
        "explore",
        "settings",
        "login",
        "signup",
        "tos",
        "privacy",
        "messages",
        "notifications",
        "compose",
        "x",
        "twitter",
    ];
    let r = raw.trim();
    if r.is_empty() {
        return None;
    }
    let handle = if r.contains("twitter.com") || r.contains("x.com") {
        let with_scheme = if r.contains("://") {
            r.to_string()
        } else {
            format!("https://{r}")
        };
        let parsed = url::Url::parse(&with_scheme).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let host = host
            .trim_start_matches("www.")
            .trim_start_matches("mobile.");
        if host != "x.com" && host != "twitter.com" {
            return None;
        }
        parsed.path_segments()?.find(|s| !s.is_empty())?.to_string()
    } else {
        r.trim_start_matches('@').to_string()
    };
    let valid = !handle.is_empty()
        && handle.len() <= 15
        && handle
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !RESERVED.contains(&handle.to_ascii_lowercase().as_str());
    valid.then(|| format!("https://x.com/{handle}"))
}

/// Merge a candidate into the pool, combining fields when the same person was already found.
pub fn merge_candidate(pool: &mut Vec<ContactCandidate>, cand: ContactCandidate) {
    if cand.name.trim().is_empty() && cand.email.is_none() {
        return;
    }
    let existing = if cand.name.trim().is_empty() {
        None
    } else {
        pool.iter_mut().find(|c| names_match(&c.name, &cand.name))
    };
    let Some(cur) = existing else {
        pool.push(cand);
        return;
    };
    let cur_class = classify_title(&cur.title);
    let new_class = classify_title(&cand.title);
    let upgrade_title = cur.title.trim().is_empty()
        || (cur_class == RoleClass::Other && new_class != RoleClass::Other);
    if upgrade_title && !cand.title.trim().is_empty() {
        cur.title = cand.title.clone();
    }
    if cur.email.is_none() && cand.email.is_some() {
        cur.email = cand.email.clone();
        cur.email_confidence = cand.email_confidence.clone();
    }
    if cur.linkedin.is_none() {
        cur.linkedin = cand.linkedin.clone();
    }
    if cur.x.is_none() {
        cur.x = cand.x.clone();
    }
    if cur.bio.is_none() {
        cur.bio = cand.bio.clone();
    }
    if !cand.source.is_empty() && !cur.source.split(',').any(|s| s == cand.source) {
        cur.source = if cur.source.is_empty() {
            cand.source
        } else {
            format!("{},{}", cur.source, cand.source)
        };
    }
}

/// Pick the best outreach target for the company's size; ties prefer having an email, then LinkedIn.
pub fn select_best_contact(
    pool: &[ContactCandidate],
    team_size: Option<u32>,
) -> Option<&ContactCandidate> {
    select_best_contact_for_channel(pool, team_size, crate::models::CHANNEL_STARTUP)
}

/// [`select_best_contact`] on a lead's outreach channel ([`contact_tier`]).
pub fn select_best_contact_for_channel<'a>(
    pool: &'a [ContactCandidate],
    team_size: Option<u32>,
    channel: &str,
) -> Option<&'a ContactCandidate> {
    pool.iter()
        .filter(|c| !c.name.trim().is_empty())
        .min_by_key(|c| {
            (
                contact_tier(&c.title, team_size, channel),
                c.email.is_none(),
                !c.linkedin
                    .as_deref()
                    .map(is_person_linkedin)
                    .unwrap_or(false),
                c.x.is_none(),
            )
        })
}

/// Best outreach targets first for a lead's channel and team size (stable for ties).
pub fn sort_contacts_for_channel(
    pool: &mut [ContactCandidate],
    team_size: Option<u32>,
    channel: &str,
) {
    pool.sort_by_key(|c| {
        (
            contact_tier(&c.title, team_size, channel),
            c.email.is_none(),
            c.linkedin.is_none(),
        )
    });
}

fn set_if_empty(field: &mut String, value: Option<&str>) {
    if field.trim().is_empty() {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
            *field = v.to_string();
        }
    }
}

/// Fill the lead's contact columns from the pool without clobbering populated fields.
/// If the lead already names a contact, only that person's details are used (never mixing in
/// another person's email/LinkedIn).
pub fn apply_contacts_to_lead(lead: &mut OutreachLead, pool: &[ContactCandidate]) {
    let team_size = parse_team_size(&lead.team_size);
    let target: Option<ContactCandidate> = if lead.contact_name.trim().is_empty() {
        select_best_contact_for_channel(pool, team_size, &lead.channel).cloned()
    } else {
        let mut merged: Vec<ContactCandidate> = Vec::new();
        for c in pool
            .iter()
            .filter(|c| names_match(&c.name, &lead.contact_name))
        {
            merge_candidate(&mut merged, c.clone());
        }
        merged.into_iter().next()
    };
    let Some(t) = target else {
        return;
    };

    set_if_empty(&mut lead.contact_name, Some(&t.name));
    set_if_empty(&mut lead.contact_title, Some(&t.title));
    if lead.email.trim().is_empty() {
        if let Some(email) = t.email.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            lead.email = email.to_string();
            // Confidence describes the email it accompanies, so it is (re)set together with it.
            lead.email_confidence = t
                .email_confidence
                .clone()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| t.source.clone());
        }
    }
    let person_linkedin = t.linkedin.as_deref().filter(|l| is_person_linkedin(l));
    set_if_empty(&mut lead.linkedin, person_linkedin);
    set_if_empty(&mut lead.x, t.x.as_deref());
}

fn existing_contact(lead: &OutreachLead) -> Option<ContactCandidate> {
    if lead.contact_name.trim().is_empty() {
        return None;
    }
    let opt = |s: &str| Some(s.trim().to_string()).filter(|v| !v.is_empty());
    Some(ContactCandidate {
        name: lead.contact_name.trim().to_string(),
        title: lead.contact_title.trim().to_string(),
        email: opt(&lead.email),
        email_confidence: opt(&lead.email_confidence),
        linkedin: opt(&lead.linkedin),
        x: opt(&lead.x),
        bio: None,
        source: "existing".into(),
    })
}

/// What the lead would look like if the pool were applied right now.
fn preview(lead: &OutreachLead, pool: &[ContactCandidate]) -> OutreachLead {
    let mut l = lead.clone();
    apply_contacts_to_lead(&mut l, pool);
    l
}

/// Attach a site-discovered personal email (jane@, jane.doe@, jdoe@ …) to the matching contact.
fn attach_email_by_pattern(pool: &mut [ContactCandidate], email: &str, domain: &str) -> bool {
    for c in pool.iter_mut().filter(|c| c.email.is_none()) {
        if hunter::generate_email_patterns(&c.name, domain)
            .iter()
            .any(|p| p.eq_ignore_ascii_case(email))
        {
            c.email = Some(email.to_string());
            c.email_confidence = Some("site:listed".into());
            return true;
        }
    }
    false
}

/// GitHub org slugs to probe when no org link was discovered (verified against the domain).
fn github_probe_slugs(company: &str, domain: Option<&str>) -> Vec<String> {
    const SUFFIXES: &[&str] = &["inc", "llc", "ltd", "corp", "co", "corporation", "limited"];
    let tokens: Vec<String> = fold_to_ascii(company)
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty() && !SUFFIXES.contains(t))
        .map(str::to_string)
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !s.is_empty() && s.len() <= 39 && !out.contains(&s) {
            out.push(s);
        }
    };
    push(tokens.join("-"));
    push(tokens.concat());
    if let Some(label) = domain.and_then(|d| d.split('.').next()) {
        push(label.to_string());
    }
    out.truncate(3);
    out
}

const PARKED_MARKERS: &[&str] = &[
    "domain is for sale",
    "buy this domain",
    "this domain may be for sale",
    "sedoparking",
    "hugedomains",
    "afternic",
    "dan.com",
    "godaddy",
    "domain parked",
];

const NON_COMPANY_HOSTS: &[&str] = &[
    "alleywatch.com",
    "techcrunch.com",
    "crunchbase.com",
    "news.crunchbase.com",
    "siliconangle.com",
    "linkedin.com",
    "twitter.com",
    "x.com",
    "facebook.com",
    "instagram.com",
    "youtube.com",
    "github.com",
    "ycombinator.com",
    "news.ycombinator.com",
    "sec.gov",
    "google.com",
    "apple.com",
    "wikipedia.org",
    "medium.com",
    "substack.com",
    "wordpress.com",
    "wp.com",
    "gravatar.com",
];

fn company_brand_tokens(company: &str) -> Vec<String> {
    let cleaned = fold_to_ascii(company).to_ascii_lowercase();
    let legal = [
        "inc",
        "incorporated",
        "llc",
        "llp",
        "ltd",
        "limited",
        "corp",
        "corporation",
        "co",
        "company",
        "hq",
        "the",
        "stealth",
        "unknown",
        "confidential",
    ];
    cleaned
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty() && !legal.contains(t))
        .map(str::to_string)
        .collect()
}

fn first_http_url_in_text(text: &str) -> Option<String> {
    for tok in text.split_whitespace() {
        let trimmed = tok.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\''));
        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn is_non_company_host(host: &str) -> bool {
    NON_COMPANY_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

fn page_matches_company(html: &str, tokens: &[String]) -> bool {
    let lower = html.to_ascii_lowercase();
    if PARKED_MARKERS.iter().any(|m| lower.contains(m)) {
        return false;
    }
    let joined = tokens.join(" ");
    if joined.len() < 3 {
        return false;
    }
    // A short first word like "Zo" alone is not sufficient evidence.
    let compact = tokens.join("");
    let words = |ch: char| !ch.is_ascii_alphanumeric();
    let normalized = lower
        .split(words)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    normalized.windows(tokens.len()).any(|w| w == tokens) || normalized.contains(&compact.as_str())
}

fn homepage_candidates(tokens: &[String]) -> Vec<String> {
    let mut urls = Vec::new();
    if let [name, suffix] = tokens {
        if name.len() >= 2
            && matches!(
                suffix.as_str(),
                "computer" | "ai" | "io" | "dev" | "app" | "tech" | "cloud"
            )
        {
            urls.push(format!("https://{name}.{suffix}"));
        }
    }
    let joined = tokens.join("");
    if joined.len() >= 3 {
        let mut slugs = vec![joined];
        if tokens.len() >= 2 && tokens[0].len() >= 4 {
            slugs.push(tokens.join("-"));
        }
        for slug in slugs {
            for tld in ["com", "ai", "io"] {
                urls.push(format!("https://{slug}.{tld}"));
            }
        }
    }
    urls
}

/// Discover a startup's homepage when `lead.website` is empty (typical for SEC Form D and RSS
/// leads): (1) inspect any funding-news article URL in `lead.notes` for an outbound link whose
/// host matches the company brand; (2) politely probe `https://{slug}.{com,ai,io}` and verify
/// the page mentions the company and isn't parked.
async fn discover_company_website(http: &HttpClient, lead: &OutreachLead) -> Option<String> {
    let tokens = company_brand_tokens(&lead.company);
    if tokens.is_empty() {
        return None;
    }
    let brand = tokens.join(" ");

    // 1. Check outbound links in any funding-news article referenced in `lead.notes`.
    if let Some(article_url) = first_http_url_in_text(&lead.notes) {
        if let Ok(resp) = http.get_text(&article_url).await {
            if (200..300).contains(&resp.status) {
                let doc = scraper::Html::parse_document(&resp.body);
                if let Ok(sel) = scraper::Selector::parse("a[href]") {
                    for el in doc.select(&sel) {
                        let Some(href) = el.value().attr("href") else {
                            continue;
                        };
                        let Ok(parsed) = url::Url::parse(href) else {
                            continue;
                        };
                        if !matches!(parsed.scheme(), "http" | "https") {
                            continue;
                        }
                        let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
                            continue;
                        };
                        let bare = host.strip_prefix("www.").unwrap_or(&host);
                        if is_non_company_host(bare) {
                            continue;
                        }
                        let anchor = el.text().collect::<String>().to_ascii_lowercase();
                        let slug_joined = tokens.join("");
                        let host_label = bare.split('.').next().unwrap_or("");
                        if (slug_joined.len() >= 3 && host_label == slug_joined)
                            || (brand.len() >= 3 && anchor.trim() == brand && parsed.path() == "/")
                        {
                            return Some(format!("{}://{}", parsed.scheme(), host));
                        }
                    }
                }
            }
        }
    }

    // Only accept a guessed URL after confirming the brand on the destination page.
    for candidate in homepage_candidates(&tokens) {
        if let Ok(resp) = http.get_text(&candidate).await {
            if (200..300).contains(&resp.status) && page_matches_company(&resp.body, &tokens) {
                if let Ok(final_u) = url::Url::parse(&resp.final_url) {
                    if let Some(h) = final_u.host_str().filter(|h| !is_non_company_host(h)) {
                        return Some(format!("{}://{h}", final_u.scheme()));
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Waterfall
// ---------------------------------------------------------------------------------------------

pub async fn enrich_lead(
    http: &HttpClient,
    lead: &mut OutreachLead,
    cfg: &Config,
    runner: Option<&dyn LlmRunner>,
    extract_cfg: &AiStageConfig,
) -> EnrichResult {
    let mut res = EnrichResult::default();
    let before = lead.clone();
    let mut pool: Vec<ContactCandidate> = Vec::new();
    let mut github_org: Option<String> = None;
    let mut fallback_emails: Vec<String> = Vec::new();

    // Step 0: contact info already captured during discovery (Form D, RSS, HN, YC, VC boards).
    res.steps_run.push("existing".into());
    if let Some(c) = existing_contact(lead) {
        pool.push(c);
    }

    // Step 1: YC / WaaS company pages (founders, bios, LinkedIn, X, GitHub).
    let yc_slug = lead.yc_slug.trim().to_string();
    if !yc_slug.is_empty() {
        let p = preview(lead, &pool);
        if p.contact_name.is_empty() || p.linkedin.is_empty() || p.x.is_empty() {
            res.steps_run.push("yc".into());
            match yc::enrich_from_yc_pages(http, &yc_slug).await {
                Ok(yc) => {
                    set_if_empty(&mut lead.website, yc.website.as_deref());
                    if lead.team_size.trim().is_empty() {
                        if let Some(n) = yc.team_size {
                            lead.team_size = n.to_string();
                        }
                    }
                    github_org =
                        github_org.or(yc.github.as_deref().and_then(github_email::org_from_url));
                    for mut f in yc.founders {
                        if f.source.is_empty() {
                            f.source = "yc".into();
                        }
                        merge_candidate(&mut pool, f);
                    }
                }
                Err(e) => res
                    .warnings
                    .push(format!("YC enrichment failed for '{yc_slug}': {e:#}")),
            }
        }
    }

    // Step 1.5: if website is still missing (common for SEC Form D and RSS leads), discover it
    // from any news article link in `notes` or polite `.com`/`.ai`/`.io` probing verified against
    // the company name (skipped when the lead has neither discovery signal nor notes).
    if lead.website.trim().is_empty()
        && (!lead.notes.trim().is_empty() || !lead.signal.trim().is_empty())
    {
        if let Some(found_url) = discover_company_website(http, lead).await {
            res.steps_run.push("website_discovery".into());
            lead.website = found_url;
        }
    }

    let domain = domain_from_website(&lead.website);

    // Step 2: company website crawl (founders/eng leads, socials, GitHub org, emails).
    if !lead.website.trim().is_empty() {
        let p = preview(lead, &pool);
        if p.contact_name.is_empty() || p.email.is_empty() || p.linkedin.is_empty() {
            res.steps_run.push("site_crawl".into());
            let crawl = site_crawler::crawl_company_site_for_channel(
                http,
                &lead.company,
                &lead.website,
                runner,
                extract_cfg,
                &lead.channel,
            )
            .await;
            res.warnings.extend(crawl.warnings.iter().cloned());
            if github_org.is_none() {
                github_org = crawl.github_org.clone();
            }
            for c in crawl.contacts {
                merge_candidate(&mut pool, c);
            }
            for email in &crawl.emails {
                let attached = domain
                    .as_deref()
                    .map(|d| attach_email_by_pattern(&mut pool, email, d))
                    .unwrap_or(false);
                if !attached && !fallback_emails.contains(email) {
                    fallback_emails.push(email.clone());
                }
            }
        }
    }

    // Step 3: GitHub org members + recent commit authors (free API).
    {
        let p = preview(lead, &pool);
        if p.contact_name.is_empty() || p.email.is_empty() {
            let token = cfg.contacts.github_token();
            let targets: Vec<(String, bool)> = match &github_org {
                Some(org) => vec![(org.clone(), false)],
                // Probing guessed slugs is only safe when we can verify the org against the domain.
                None if domain.is_some() => github_probe_slugs(&lead.company, domain.as_deref())
                    .into_iter()
                    .map(|s| (s, true))
                    .collect(),
                None => Vec::new(),
            };
            for (org, verify) in targets {
                res.steps_run.push(format!("github:{org}"));
                let gh = github_email::lookup_github_org(
                    http,
                    &org,
                    domain.as_deref(),
                    token.as_deref(),
                    verify,
                )
                .await;
                res.warnings.extend(gh.warnings);
                let accepted = gh.org_found && (!verify || gh.org_verified);
                for c in gh.contacts {
                    merge_candidate(&mut pool, c);
                }
                if accepted || gh.rate_limited {
                    break;
                }
            }
        }
    }

    // Step 4: Hunter — verify guessed patterns for a known name, else domain search.
    if let Some(domain) = domain
        .as_deref()
        .filter(|_| lead.status.eq_ignore_ascii_case("go"))
    {
        let p = preview(lead, &pool);
        if p.email.is_empty() {
            if let Some(key) = cfg.contacts.hunter_api_key() {
                if !p.contact_name.is_empty() {
                    res.steps_run.push("hunter_verify".into());
                    // first@, first.last@, flast@ — stop at the first deliverable/catch-all hit.
                    for guess in hunter::generate_email_patterns(&p.contact_name, domain)
                        .into_iter()
                        .take(3)
                    {
                        match hunter::verify_email(http, &guess, &key).await {
                            Ok(Some((email, status))) => {
                                merge_candidate(
                                    &mut pool,
                                    ContactCandidate {
                                        name: p.contact_name.clone(),
                                        title: p.contact_title.clone(),
                                        email: Some(email),
                                        email_confidence: Some(format!("hunter:{status}")),
                                        source: "hunter".into(),
                                        ..Default::default()
                                    },
                                );
                                break;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                res.warnings.push(format!("Hunter verify failed: {e:#}"));
                                break;
                            }
                        }
                    }
                } else {
                    res.steps_run.push("hunter_domain_search".into());
                    match hunter::domain_search(http, domain, &key).await {
                        Ok(found) => found
                            .into_iter()
                            .for_each(|c| merge_candidate(&mut pool, c)),
                        Err(e) => res
                            .warnings
                            .push(format!("Hunter domain search failed: {e:#}")),
                    }
                }
            }
        }
    }

    // Step 5: Apollo people search (name, title, LinkedIn, verified email).
    if let Some(domain) = domain
        .as_deref()
        .filter(|_| lead.status.eq_ignore_ascii_case("go"))
    {
        let p = preview(lead, &pool);
        if p.email.is_empty() || p.linkedin.is_empty() {
            if let Some(key) = cfg.contacts.apollo_api_key() {
                res.steps_run.push("apollo".into());
                match apollo::people_search(http, domain, &key).await {
                    Ok(found) => found
                        .into_iter()
                        .for_each(|c| merge_candidate(&mut pool, c)),
                    Err(e) => res
                        .warnings
                        .push(format!("Apollo people search failed: {e:#}")),
                }
            }
        }
    }

    // Final assembly: best contact for the team size, never clobbering populated fields.
    apply_contacts_to_lead(lead, &pool);
    if lead.email.trim().is_empty() {
        // Last resort: a company mailbox listed on the site (founders@ / hello@ …).
        if let Some(email) = fallback_emails.iter().find(|email| {
            let local = email.split('@').next().unwrap_or_default();
            (is_generic_mailbox(email) || local.eq_ignore_ascii_case("founders"))
                && !is_noreply_mailbox(email)
                && domain
                    .as_ref()
                    .is_some_and(|d| email_matches_domain(email, d))
        }) {
            lead.email = email.clone();
            lead.email_confidence = "site:generic".into();
        }
    }

    sort_contacts_for_channel(&mut pool, parse_team_size(&lead.team_size), &lead.channel);
    res.contacts_found = pool;
    res.updated = *lead != before;
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AiStageConfig, HttpConfig};

    fn cand(name: &str, title: &str) -> ContactCandidate {
        ContactCandidate {
            name: name.into(),
            title: title.into(),
            source: "test".into(),
            ..Default::default()
        }
    }

    #[test]
    fn classify_titles() {
        assert_eq!(classify_title("Co-founder & CTO"), RoleClass::Cto);
        assert_eq!(classify_title("Chief Technology Officer"), RoleClass::Cto);
        assert_eq!(classify_title("Co-Founder & CEO"), RoleClass::Founder);
        assert_eq!(classify_title("CEO"), RoleClass::Ceo);
        assert_eq!(classify_title("VP of Engineering"), RoleClass::EngLeader);
        assert_eq!(classify_title("Head of Engineering"), RoleClass::EngLeader);
        assert_eq!(
            classify_title("Director of Platform Engineering"),
            RoleClass::EngLeader
        );
        assert_eq!(
            classify_title("Engineering Manager, Infra"),
            RoleClass::EngManager
        );
        assert_eq!(classify_title("Founding Engineer"), RoleClass::Engineer);
        assert_eq!(
            classify_title("Senior Software Engineer"),
            RoleClass::Engineer
        );
        assert_eq!(classify_title("Director of Marketing"), RoleClass::Other);
        assert_eq!(classify_title("Investor"), RoleClass::Other);
        assert_eq!(classify_title(""), RoleClass::Other);
    }

    #[test]
    fn best_contact_depends_on_team_size() {
        let pool = vec![
            cand("Ava Chen", "CEO & Co-founder"),
            cand("Ben Ortiz", "Co-founder & CTO"),
            cand("Cara Diaz", "VP Engineering"),
            cand("Dan Ng", "Engineering Manager"),
        ];
        assert_eq!(
            select_best_contact(&pool, Some(15)).unwrap().name,
            "Ben Ortiz"
        );
        assert_eq!(select_best_contact(&pool, None).unwrap().name, "Ben Ortiz");
        assert_eq!(
            select_best_contact(&pool, Some(80)).unwrap().name,
            "Cara Diaz"
        );

        let no_vp = vec![
            cand("Ava Chen", "CEO"),
            cand("Dan Ng", "Engineering Manager"),
        ];
        assert_eq!(
            select_best_contact(&no_vp, Some(60)).unwrap().name,
            "Dan Ng"
        );
        assert_eq!(
            select_best_contact(&no_vp, Some(12)).unwrap().name,
            "Ava Chen"
        );
    }

    #[test]
    fn best_contact_tie_prefers_email() {
        let mut with_email = cand("Eve Park", "Co-founder");
        with_email.email = Some("eve@acme.ai".into());
        let pool = vec![cand("Finn Lee", "Co-founder"), with_email];
        assert_eq!(
            select_best_contact(&pool, Some(12)).unwrap().name,
            "Eve Park"
        );
    }

    #[test]
    fn team_size_parsing() {
        assert_eq!(parse_team_size("25"), Some(25));
        assert_eq!(parse_team_size("11-50"), Some(30));
        assert_eq!(parse_team_size("~40 employees"), Some(40));
        assert_eq!(parse_team_size(""), None);
    }

    #[test]
    fn name_helpers() {
        assert_eq!(
            name_tokens("Dr. José O'Brien-Smith (Joe), PhD"),
            vec!["jose", "obriensmith"]
        );
        assert!(names_match("Jane A. Doe", "jane doe"));
        assert!(names_match("Zoë Kravitz", "Zoe Kravitz"));
        assert!(!names_match("Jane Doe", "Jane Smith"));
        assert!(!names_match("Jane", "Jane Doe"));
    }

    #[test]
    fn url_and_email_helpers() {
        assert_eq!(
            domain_from_website("https://www.Acme.ai/about").as_deref(),
            Some("acme.ai")
        );
        assert_eq!(domain_from_website("acme.ai").as_deref(), Some("acme.ai"));
        assert_eq!(domain_from_website(""), None);
        assert!(email_matches_domain("jane@eng.acme.ai", "acme.ai"));
        assert!(!email_matches_domain("jane@notacme.ai", "acme.ai"));
        assert!(is_generic_mailbox("info@acme.ai"));
        assert!(is_noreply_mailbox("noreply@acme.ai"));
        assert!(!is_generic_mailbox("founders@acme.ai"));
        assert_eq!(
            normalize_linkedin_url("linkedin.com/in/jane-doe/?utm=x").as_deref(),
            Some("https://www.linkedin.com/in/jane-doe")
        );
        assert_eq!(normalize_linkedin_url("https://example.com/in/x"), None);
        assert_eq!(
            normalize_x_url("https://twitter.com/janedoe?lang=en").as_deref(),
            Some("https://x.com/janedoe")
        );
        assert_eq!(
            normalize_x_url("@jane_doe").as_deref(),
            Some("https://x.com/jane_doe")
        );
        assert_eq!(
            normalize_x_url("https://twitter.com/intent/tweet?text=hi"),
            None
        );
    }

    #[test]
    fn merge_combines_same_person_across_sources() {
        let mut pool = vec![cand("Jane Doe", "")];
        let mut gh = cand("Jane A. Doe", "Co-founder & CTO");
        gh.email = Some("jane@acme.ai".into());
        gh.email_confidence = Some("github:commit".into());
        gh.source = "github".into();
        merge_candidate(&mut pool, gh);
        let mut ap = cand("Jane Doe", "CTO");
        ap.linkedin = Some("https://www.linkedin.com/in/janedoe".into());
        ap.email = Some("other@acme.ai".into());
        ap.source = "apollo".into();
        merge_candidate(&mut pool, ap);

        assert_eq!(pool.len(), 1);
        let j = &pool[0];
        assert_eq!(j.title, "Co-founder & CTO");
        assert_eq!(j.email.as_deref(), Some("jane@acme.ai"));
        assert_eq!(
            j.linkedin.as_deref(),
            Some("https://www.linkedin.com/in/janedoe")
        );
        assert_eq!(j.source, "test,github,apollo");
    }

    #[test]
    fn apply_never_clobbers_and_keeps_existing_contact_identity() {
        let mut lead = OutreachLead {
            company: "Acme".into(),
            contact_name: "Jane Doe".into(),
            linkedin: "https://www.linkedin.com/in/keep-me".into(),
            team_size: "15".into(),
            ..Default::default()
        };
        let mut cto = cand("Ben Ortiz", "CTO");
        cto.email = Some("ben@acme.ai".into());
        let mut jane = cand("Jane Doe", "Co-founder & CEO");
        jane.email = Some("jane@acme.ai".into());
        jane.email_confidence = Some("hunter:valid".into());
        jane.linkedin = Some("https://www.linkedin.com/in/other".into());
        jane.x = Some("https://x.com/janedoe".into());

        apply_contacts_to_lead(&mut lead, &[cto, jane]);
        assert_eq!(lead.contact_name, "Jane Doe");
        assert_eq!(lead.contact_title, "Co-founder & CEO");
        assert_eq!(
            lead.email, "jane@acme.ai",
            "must not take another person's email"
        );
        assert_eq!(lead.email_confidence, "hunter:valid");
        assert_eq!(lead.linkedin, "https://www.linkedin.com/in/keep-me");
        assert_eq!(lead.x, "https://x.com/janedoe");
    }

    #[test]
    fn apply_picks_best_when_no_contact_and_skips_company_linkedin() {
        let mut lead = OutreachLead {
            team_size: "90".into(),
            ..Default::default()
        };
        let mut vp = cand("Cara Diaz", "VP Engineering");
        vp.linkedin = Some("https://www.linkedin.com/company/acme".into());
        apply_contacts_to_lead(&mut lead, &[cand("Ava Chen", "CEO"), vp]);
        assert_eq!(lead.contact_name, "Cara Diaz");
        assert_eq!(lead.contact_title, "VP Engineering");
        assert_eq!(
            lead.linkedin, "",
            "company pages are not a contact's LinkedIn"
        );
        assert_eq!(lead.email, "");
    }

    #[test]
    fn classify_title_recognizes_multi_track_leaders() {
        for title in [
            "CISO",
            "Chief Information Security Officer",
            "Head of Security",
            "VP of Solutions Engineering",
            "Head of Infrastructure",
            "Director of Cloud & Platform",
            "Head of Data",
            "VP of Cybersecurity",
        ] {
            assert_eq!(classify_title(title), RoleClass::EngLeader, "{title}");
        }
        assert_eq!(classify_title("Head of Marketing"), RoleClass::Other);
    }

    #[test]
    fn site_email_attaches_to_matching_contact() {
        let mut pool = vec![cand("Jane Doe", "CTO"), cand("Ben Ortiz", "CEO")];
        assert!(attach_email_by_pattern(
            &mut pool,
            "bortiz@acme.ai",
            "acme.ai"
        ));
        assert_eq!(pool[1].email.as_deref(), Some("bortiz@acme.ai"));
        assert!(!attach_email_by_pattern(
            &mut pool,
            "random@acme.ai",
            "acme.ai"
        ));
    }

    #[test]
    fn github_probe_slugs_are_sanitized() {
        assert_eq!(
            github_probe_slugs("Acme AI, Inc.", Some("acme.ai")),
            vec!["acme-ai", "acmeai", "acme"]
        );
        assert_eq!(github_probe_slugs("Zeta", Some("zeta.dev")), vec!["zeta"]);
    }

    fn offline_cfg() -> Config {
        let mut cfg = Config::default();
        cfg.contacts.hunter_api_key_env = "JOB_HUNT_TEST_UNSET_HUNTER_KEY_9F2".into();
        cfg.contacts.apollo_api_key_env = "JOB_HUNT_TEST_UNSET_APOLLO_KEY_9F2".into();
        cfg.contacts.github_token_env = "JOB_HUNT_TEST_UNSET_GH_TOKEN_9F2".into();
        cfg
    }

    fn offline_http(dir: &std::path::Path) -> HttpClient {
        HttpClient::new(HttpConfig::default(), dir.to_path_buf()).unwrap()
    }

    fn extract_cfg() -> AiStageConfig {
        crate::config::AiSettings::default().extract
    }

    #[tokio::test]
    async fn enrich_fully_populated_lead_runs_no_network_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let http = offline_http(tmp.path());
        let mut lead = OutreachLead {
            company: "Acme".into(),
            website: "https://acme.invalid".into(),
            contact_name: "Jane Doe".into(),
            contact_title: "CTO".into(),
            email: "jane@acme.invalid".into(),
            linkedin: "https://www.linkedin.com/in/janedoe".into(),
            x: "https://x.com/janedoe".into(),
            ..Default::default()
        };
        let before = lead.clone();
        let res = enrich_lead(&http, &mut lead, &offline_cfg(), None, &extract_cfg()).await;
        assert_eq!(res.steps_run, vec!["existing"]);
        assert!(!res.updated);
        assert_eq!(lead, before);
        assert_eq!(res.contacts_found.len(), 1);
    }

    #[test]
    fn short_brand_needs_the_full_name_for_homepage_verification() {
        let tokens = company_brand_tokens("Zo Computer, Inc.");
        assert_eq!(homepage_candidates(&tokens)[0], "https://zo.computer");
        assert!(page_matches_company("<title>Zo Computer</title>", &tokens));
        assert!(!page_matches_company(
            "<title>Zo Insurance</title>",
            &tokens
        ));
        assert!(!page_matches_company(
            "Zo Computer domain is for sale",
            &tokens
        ));
        assert!(homepage_candidates(&company_brand_tokens("Stealth Co")).is_empty());
    }

    #[tokio::test]
    async fn enrich_without_website_or_keys_is_a_safe_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let http = offline_http(tmp.path());
        let mut lead = OutreachLead {
            company: "Stealth Co".into(),
            ..Default::default()
        };
        let res = enrich_lead(&http, &mut lead, &offline_cfg(), None, &extract_cfg()).await;
        assert_eq!(res.steps_run, vec!["existing"]);
        assert!(!res.updated);
        assert!(res.warnings.is_empty());
    }

    #[test]
    fn company_tiers_rank_managers_then_directors_then_recruiters() {
        let cases = [
            ("Engineering Manager", 0),
            ("Senior Software Engineering Manager", 0),
            ("Software Development Manager II", 0),
            ("VP, Software Engineering Manager", 0),
            ("Manager, Software Engineering", 0),
            ("IT Manager", 0),
            ("Director of Engineering", 1),
            ("Senior Director, Software Engineering", 1),
            ("Head of Platform Engineering", 1),
            ("Director of IT", 1),
            ("University Recruiter", 2),
            ("Campus Recruiting Lead", 2),
            ("Recruiter, University Relations", 2),
            ("Early Career Talent Acquisition Partner", 2),
            ("Technical Recruiter", 3),
            ("Technical Recruiting Manager", 3),
            ("Talent Acquisition Partner, Engineering", 3),
            ("Recruiter", 4),
            ("Director of Talent Acquisition", 4),
            ("VP of Engineering", 5),
            ("Chief Technology Officer", 5),
            ("CIO", 5),
            ("Engineering Lead", 5),
            ("Senior Software Engineer", 6),
            ("Co-founder & CEO", 7),
            ("Technical Account Manager", 8),
            ("Business Development Manager", 8),
            ("Product Manager", 8),
            ("Board Director, Technology Committee", 8),
            ("", 8),
        ];
        for (title, tier) in cases {
            assert_eq!(company_contact_tier(title), tier, "{title}");
        }
        assert_eq!(contact_tier("Engineering Manager", Some(12), "company"), 0);
        assert_eq!(contact_tier("CTO", Some(12), "company"), 5);
        assert_eq!(contact_tier("CTO", Some(12), "startup"), 0);
        assert_eq!(contact_tier("CTO", Some(12), ""), 0);
    }

    #[test]
    fn best_contact_follows_the_lead_channel() {
        let pool = vec![
            cand("Jane Doe", "Co-founder & CTO"),
            cand("Ann Lee", "University Recruiter"),
            cand("Bob Ray", "Software Development Manager"),
            cand("Cal Fox", "Director of Engineering"),
        ];
        let best = |channel: &str| {
            select_best_contact_for_channel(&pool, Some(14), channel)
                .unwrap()
                .name
                .clone()
        };
        assert_eq!(best("company"), "Bob Ray");
        assert_eq!(best("startup"), "Jane Doe");
        assert_eq!(
            select_best_contact(&pool, Some(14)).unwrap().name,
            "Jane Doe"
        );

        let mut sorted = pool.clone();
        sort_contacts_for_channel(&mut sorted, Some(14), "company");
        let names: Vec<&str> = sorted.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Bob Ray", "Cal Fox", "Ann Lee", "Jane Doe"]);

        let mut lead = OutreachLead {
            company: "Gateway Bank".into(),
            team_size: "12000".into(),
            channel: CHANNEL_COMPANY.into(),
            ..Default::default()
        };
        apply_contacts_to_lead(&mut lead, &pool);
        assert_eq!(lead.contact_name, "Bob Ray");
        assert_eq!(lead.contact_title, "Software Development Manager");
    }
}
