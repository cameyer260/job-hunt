//! GitHub org lookup (free API): org profile, public members, and recent commit authors on the
//! most recently pushed repos → technical founders / engineers with real names and emails.
//!
//! Precision rule: a commit author is only kept if their email is on the company domain or they
//! are a public member of the org — so outside open-source contributors are never mistaken for
//! company staff.

use crate::contacts::{
    classify_title, domain_from_website, email_matches_domain, is_noreply_mailbox,
    normalize_linkedin_url, normalize_x_url, RoleClass,
};
use crate::http::HttpClient;
use crate::models::ContactCandidate;
use anyhow::anyhow;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::HashMap;

const API: &str = "https://api.github.com";
const MAX_MEMBERS: usize = 10;
const MAX_REPOS_FOR_COMMITS: usize = 2;
const MAX_USER_PROFILES: usize = 2;

/// Paths on github.com that are product pages, not orgs/users.
const RESERVED_PATHS: &[&str] = &[
    "about",
    "apps",
    "blog",
    "collections",
    "contact",
    "customer-stories",
    "enterprise",
    "events",
    "explore",
    "features",
    "join",
    "login",
    "marketplace",
    "new",
    "notifications",
    "orgs",
    "pricing",
    "readme",
    "security",
    "settings",
    "signup",
    "site",
    "sponsors",
    "team",
    "topics",
    "trending",
    "users",
    "home",
    "logout",
    "search",
    "github",
    "resources",
    "solutions",
    "organizations",
    "codespaces",
    "copilot",
    "pulls",
    "issues",
];

/// Outcome of one org lookup (warnings surface in `EnrichResult`).
#[derive(Debug, Clone, Default)]
pub struct GithubLookup {
    pub org_found: bool,
    /// True when the org's blog/email points at the company domain.
    pub org_verified: bool,
    pub rate_limited: bool,
    pub contacts: Vec<ContactCandidate>,
    pub warnings: Vec<String>,
}

/// GitHub logins: 1–39 chars of `[A-Za-z0-9-]`, not starting/ending with `-`.
pub fn is_valid_login(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `https://github.com/acme-ai/repo` / `github.com/orgs/acme-ai` / `acme-ai` → `acme-ai`.
pub fn org_from_url(raw: &str) -> Option<String> {
    let r = raw.trim().trim_end_matches('/');
    if r.is_empty() {
        return None;
    }
    if !r.contains('/') && !r.contains('.') {
        return is_valid_login(r).then(|| r.to_string());
    }
    let with_scheme = if r.contains("://") {
        r.to_string()
    } else {
        format!("https://{r}")
    };
    let parsed = url::Url::parse(&with_scheme).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "github.com" && host != "www.github.com" {
        return None;
    }
    let mut segs = parsed.path_segments()?.filter(|s| !s.is_empty());
    let mut first = segs.next()?.to_string();
    if first.eq_ignore_ascii_case("orgs") {
        first = segs.next()?.to_string();
    }
    if RESERVED_PATHS.contains(&first.to_ascii_lowercase().as_str()) || !is_valid_login(&first) {
        return None;
    }
    Some(first)
}

fn is_bot(name: &str, login: Option<&str>) -> bool {
    let n = name.to_ascii_lowercase();
    let l = login.unwrap_or("").to_ascii_lowercase();
    l.ends_with("[bot]")
        || n.ends_with("[bot]")
        || n.contains("dependabot")
        || n.contains("renovate")
        || n.contains("github-actions")
        || n == "github"
        || l.ends_with("-bot")
        || n.ends_with(" bot")
}

/// Infer a role label from a GitHub bio, e.g. "Co-founder & CTO @acme" → "Co-founder & CTO".
pub fn infer_title_from_bio(bio: &str) -> Option<String> {
    let b = bio.to_lowercase();
    let founder = b.contains("founder");
    let title = match classify_title(bio) {
        RoleClass::Cto if founder => "Co-founder & CTO",
        RoleClass::Cto => "CTO",
        RoleClass::Founder if b.contains("ceo") => "Co-founder & CEO",
        RoleClass::Founder => "Co-founder",
        RoleClass::Ceo => "CEO",
        RoleClass::EngLeader => "Engineering Leader",
        RoleClass::EngManager => "Engineering Manager",
        RoleClass::Engineer => "Engineer",
        RoleClass::Other => return None,
    };
    Some(title.to_string())
}

#[derive(Debug, Deserialize)]
struct GhOrg {
    #[serde(default)]
    blog: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhLogin {
    login: String,
}

#[derive(Debug, Deserialize)]
struct GhRepo {
    name: String,
    #[serde(default)]
    fork: bool,
    #[serde(default)]
    archived: bool,
}

#[derive(Debug, Deserialize)]
struct GhCommitItem {
    commit: GhCommit,
    #[serde(default)]
    author: Option<GhLogin>,
}

#[derive(Debug, Deserialize)]
struct GhCommit {
    #[serde(default)]
    author: Option<GhGitAuthor>,
}

#[derive(Debug, Deserialize)]
struct GhGitAuthor {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhUser {
    login: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    bio: Option<String>,
    #[serde(default)]
    twitter_username: Option<String>,
    #[serde(default)]
    blog: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

/// Aggregated commit author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitAuthor {
    pub name: String,
    pub email: String,
    pub login: Option<String>,
    pub commits: usize,
    pub domain_match: bool,
}

/// Aggregate non-bot, non-noreply commit authors from `/repos/{o}/{r}/commits` bodies,
/// company-domain emails first, then by commit count.
pub fn parse_commit_authors(bodies: &[String], company_domain: Option<&str>) -> Vec<CommitAuthor> {
    let mut by_email: HashMap<String, CommitAuthor> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for body in bodies {
        let Ok(items) = serde_json::from_str::<Vec<GhCommitItem>>(body) else {
            continue;
        };
        for item in items {
            let Some(author) = item.commit.author else {
                continue;
            };
            let name = author.name.unwrap_or_default().trim().to_string();
            let email = author.email.unwrap_or_default().trim().to_ascii_lowercase();
            let login = item.author.map(|a| a.login);
            if name.is_empty()
                || !email.contains('@')
                || is_noreply_mailbox(&email)
                || email.ends_with("@localhost")
                || email.ends_with(".local")
                || is_bot(&name, login.as_deref())
            {
                continue;
            }
            let entry = by_email.entry(email.clone()).or_insert_with(|| {
                order.push(email.clone());
                CommitAuthor {
                    name: name.clone(),
                    email: email.clone(),
                    login: login.clone(),
                    commits: 0,
                    domain_match: company_domain
                        .map(|d| email_matches_domain(&email, d))
                        .unwrap_or(false),
                }
            });
            entry.commits += 1;
            if entry.login.is_none() {
                entry.login = login;
            }
        }
    }
    let mut out: Vec<CommitAuthor> = order
        .into_iter()
        .filter_map(|e| by_email.remove(&e))
        .collect();
    out.sort_by(|a, b| {
        b.domain_match
            .cmp(&a.domain_match)
            .then(b.commits.cmp(&a.commits))
    });
    out
}

fn api_headers(token: Option<&str>) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        ACCEPT,
        HeaderValue::from_static("application/vnd.github+json"),
    );
    h.insert(
        "X-GitHub-Api-Version",
        HeaderValue::from_static("2022-11-28"),
    );
    if let Some(t) = token.map(str::trim).filter(|t| !t.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(&format!("Bearer {t}")) {
            h.insert(AUTHORIZATION, v);
        }
    }
    h
}

enum GhError {
    RateLimited(String),
    Other(anyhow::Error),
}

/// GET + decode. `Ok(None)` on 404 (absent org/user/repo).
async fn gh_get<T: DeserializeOwned>(
    http: &HttpClient,
    url: &str,
    token: Option<&str>,
) -> std::result::Result<Option<T>, GhError> {
    let resp = http
        .get_text_with_headers(url, api_headers(token))
        .await
        .map_err(GhError::Other)?;
    match resp.status {
        200 => serde_json::from_str(&resp.body)
            .map(Some)
            .map_err(|e| GhError::Other(anyhow!("Unexpected GitHub response from {url}: {e}"))),
        404 | 409 => Ok(None), // 409 = empty repository
        403 | 429 => Err(GhError::RateLimited(format!(
            "GitHub API rate limit / access denied (HTTP {}) — set GITHUB_TOKEN for 5,000 req/h",
            resp.status
        ))),
        s => Err(GhError::Other(anyhow!(
            "GitHub HTTP {s} for {url}: {}",
            resp.body.chars().take(200).collect::<String>()
        ))),
    }
}

fn org_matches_domain(org: &GhOrg, domain: Option<&str>) -> bool {
    let Some(domain) = domain else {
        return false;
    };
    let blog_ok = org
        .blog
        .as_deref()
        .and_then(domain_from_website)
        .map(|b| {
            b == domain || b.ends_with(&format!(".{domain}")) || domain.ends_with(&format!(".{b}"))
        })
        .unwrap_or(false);
    let email_ok = org
        .email
        .as_deref()
        .map(|e| email_matches_domain(e, domain))
        .unwrap_or(false);
    blog_ok || email_ok
}

fn user_to_candidate(
    user: &GhUser,
    commit: Option<&CommitAuthor>,
    is_member: bool,
) -> ContactCandidate {
    let bio = user.bio.as_deref().map(str::trim).filter(|b| !b.is_empty());
    let title = bio.and_then(infer_title_from_bio).unwrap_or_else(|| {
        if is_member {
            "GitHub org member"
        } else {
            "GitHub contributor"
        }
        .into()
    });
    let profile_email = user
        .email
        .as_deref()
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| e.contains('@') && !is_noreply_mailbox(e));
    // Prefer the company-domain commit email over a public profile email.
    let (email, confidence) = match (commit, profile_email) {
        (Some(c), _) if c.domain_match => (Some(c.email.clone()), Some("github:commit".into())),
        (_, Some(p)) => (Some(p), Some("github:profile".into())),
        (Some(c), None) => (Some(c.email.clone()), Some("github:commit".into())),
        (None, None) => (None, None),
    };
    let linkedin = user.blog.as_deref().and_then(normalize_linkedin_url);
    ContactCandidate {
        name: user
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| commit.map(|c| c.name.clone()))
            .unwrap_or_else(|| user.login.clone()),
        title,
        email,
        email_confidence: confidence,
        linkedin,
        x: user.twitter_username.as_deref().and_then(normalize_x_url),
        bio: bio.map(str::to_string),
        source: "github".into(),
    }
}

/// Look up `org_slug`. With `require_domain_match`, an org whose blog/email doesn't reference
/// `company_domain` is treated as a different company and yields no contacts (used for probes).
pub async fn lookup_github_org(
    http: &HttpClient,
    org_slug: &str,
    company_domain: Option<&str>,
    github_token: Option<&str>,
    require_domain_match: bool,
) -> GithubLookup {
    let mut out = GithubLookup::default();
    let org_slug = org_slug.trim();
    if !is_valid_login(org_slug) {
        out.warnings.push(format!(
            "Skipped GitHub lookup: '{org_slug}' is not a valid org login"
        ));
        return out;
    }
    macro_rules! fetch {
        ($ty:ty, $url:expr) => {
            match gh_get::<$ty>(http, &$url, github_token).await {
                Ok(v) => v,
                Err(GhError::RateLimited(msg)) => {
                    out.rate_limited = true;
                    out.warnings.push(msg);
                    None
                }
                Err(GhError::Other(e)) => {
                    out.warnings
                        .push(format!("GitHub lookup for '{org_slug}': {e:#}"));
                    None
                }
            }
        };
    }

    let Some(org) = fetch!(GhOrg, format!("{API}/orgs/{org_slug}")) else {
        return out;
    };
    out.org_found = true;
    out.org_verified = org_matches_domain(&org, company_domain);
    if require_domain_match && !out.org_verified {
        return out;
    }

    let members: Vec<String> = fetch!(
        Vec<GhLogin>,
        format!("{API}/orgs/{org_slug}/public_members?per_page={MAX_MEMBERS}")
    )
    .unwrap_or_default()
    .into_iter()
    .map(|m| m.login)
    .collect();
    if out.rate_limited {
        return out;
    }

    let repos: Vec<GhRepo> = fetch!(
        Vec<GhRepo>,
        format!("{API}/orgs/{org_slug}/repos?sort=pushed&per_page=3")
    )
    .unwrap_or_default();
    let mut commit_bodies: Vec<String> = Vec::new();
    for repo in repos
        .iter()
        .filter(|r| !r.fork && !r.archived)
        .take(MAX_REPOS_FOR_COMMITS)
    {
        if out.rate_limited {
            break;
        }
        let url = format!("{API}/repos/{org_slug}/{}/commits?per_page=10", repo.name);
        if let Some(items) = fetch!(serde_json::Value, url) {
            commit_bodies.push(items.to_string());
        }
    }

    let is_member = |login: Option<&str>| {
        login
            .map(|l| members.iter().any(|m| m.eq_ignore_ascii_case(l)))
            .unwrap_or(false)
    };
    let authors: Vec<CommitAuthor> = parse_commit_authors(&commit_bodies, company_domain)
        .into_iter()
        .filter(|a| a.domain_match || is_member(a.login.as_deref()))
        .collect();

    // Profiles: top public members first, then top commit authors, up to MAX_USER_PROFILES.
    let mut logins: Vec<String> = members.iter().take(MAX_USER_PROFILES).cloned().collect();
    for a in &authors {
        if logins.len() >= MAX_USER_PROFILES {
            break;
        }
        if let Some(l) = &a.login {
            if !logins.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                logins.push(l.clone());
            }
        }
    }

    let mut used_emails: Vec<String> = Vec::new();
    for login in logins {
        if out.rate_limited || !is_valid_login(&login) {
            continue;
        }
        let Some(user) = fetch!(GhUser, format!("{API}/users/{login}")) else {
            continue;
        };
        let commit = authors.iter().find(|a| {
            a.login
                .as_deref()
                .map(|l| l.eq_ignore_ascii_case(&login))
                .unwrap_or(false)
        });
        let member = is_member(Some(&login));
        let cand = user_to_candidate(&user, commit, member);
        if let Some(e) = &cand.email {
            used_emails.push(e.clone());
        }
        out.contacts.push(cand);
    }

    // Remaining qualified commit authors without a fetched profile.
    for a in authors {
        if used_emails.contains(&a.email) {
            continue;
        }
        out.contacts.push(ContactCandidate {
            name: a.name,
            title: "GitHub contributor".into(),
            email: Some(a.email),
            email_confidence: Some("github:commit".into()),
            linkedin: None,
            x: None,
            bio: None,
            source: "github".into(),
        });
    }
    out
}

/// Contacts for `org_slug` (org assumed to belong to the company, e.g. linked from its site).
pub async fn lookup_github_contacts(
    http: &HttpClient,
    org_slug: &str,
    company_domain: Option<&str>,
    github_token: Option<&str>,
) -> Vec<ContactCandidate> {
    let res = lookup_github_org(http, org_slug, company_domain, github_token, false).await;
    for w in &res.warnings {
        tracing::warn!("{w}");
    }
    res.contacts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_from_various_urls() {
        assert_eq!(
            org_from_url("https://github.com/acme-ai").as_deref(),
            Some("acme-ai")
        );
        assert_eq!(
            org_from_url("github.com/acme-ai/engine/tree/main").as_deref(),
            Some("acme-ai")
        );
        assert_eq!(
            org_from_url("https://github.com/orgs/acme-ai/people").as_deref(),
            Some("acme-ai")
        );
        assert_eq!(org_from_url("acme-ai").as_deref(), Some("acme-ai"));
        assert_eq!(org_from_url("https://github.com/features/actions"), None);
        assert_eq!(org_from_url("https://gitlab.com/acme"), None);
        assert_eq!(org_from_url("../../etc"), None);
    }

    #[test]
    fn login_validation_blocks_path_injection() {
        assert!(is_valid_login("acme-ai"));
        assert!(!is_valid_login("acme/../../user"));
        assert!(!is_valid_login("-acme"));
        assert!(!is_valid_login(""));
    }

    #[test]
    fn commit_authors_skip_noreply_bots_and_rank_domain_first() {
        let body = r#"[
          {"commit":{"author":{"name":"Jane Doe","email":"jane@gmail.com"}},"author":{"login":"janed"}},
          {"commit":{"author":{"name":"Jane Doe","email":"jane@gmail.com"}},"author":{"login":"janed"}},
          {"commit":{"author":{"name":"Ben Ortiz","email":"ben@acme.ai"}},"author":{"login":"bortiz"}},
          {"commit":{"author":{"name":"Ghost","email":"123+ghost@users.noreply.github.com"}},"author":null},
          {"commit":{"author":{"name":"dependabot[bot]","email":"49699333+dependabot[bot]@users.noreply.github.com"}},"author":{"login":"dependabot[bot]"}},
          {"commit":{"author":{"name":"Renovate Bot","email":"bot@renovateapp.com"}},"author":null}
        ]"#;
        let authors = parse_commit_authors(&[body.to_string()], Some("acme.ai"));
        assert_eq!(authors.len(), 2);
        assert_eq!(authors[0].email, "ben@acme.ai");
        assert!(authors[0].domain_match);
        assert_eq!(authors[1].email, "jane@gmail.com");
        assert_eq!(authors[1].commits, 2);
        assert_eq!(authors[1].login.as_deref(), Some("janed"));
    }

    #[test]
    fn bio_title_inference() {
        assert_eq!(
            infer_title_from_bio("Co-founder & CTO @acme").as_deref(),
            Some("Co-founder & CTO")
        );
        assert_eq!(
            infer_title_from_bio("Founder, CEO at Acme").as_deref(),
            Some("Co-founder & CEO")
        );
        assert_eq!(infer_title_from_bio("Director of Photography"), None);
        assert_eq!(infer_title_from_bio("I like rust"), None);
    }

    #[test]
    fn org_domain_verification() {
        let org = GhOrg {
            blog: Some("https://www.acme.ai".into()),
            email: None,
        };
        assert!(org_matches_domain(&org, Some("acme.ai")));
        assert!(!org_matches_domain(&org, Some("other.io")));
        assert!(!org_matches_domain(&org, None));
        let org = GhOrg {
            blog: None,
            email: Some("hello@acme.ai".into()),
        };
        assert!(org_matches_domain(&org, Some("acme.ai")));
    }

    #[test]
    fn user_candidate_prefers_domain_commit_email_and_maps_socials() {
        let user = GhUser {
            login: "bortiz".into(),
            name: Some("Ben Ortiz".into()),
            bio: Some("Co-founder & CTO at Acme".into()),
            twitter_username: Some("benortiz".into()),
            blog: Some("https://linkedin.com/in/benortiz".into()),
            email: Some("ben@gmail.com".into()),
        };
        let commit = CommitAuthor {
            name: "Ben Ortiz".into(),
            email: "ben@acme.ai".into(),
            login: Some("bortiz".into()),
            commits: 3,
            domain_match: true,
        };
        let c = user_to_candidate(&user, Some(&commit), true);
        assert_eq!(c.title, "Co-founder & CTO");
        assert_eq!(c.email.as_deref(), Some("ben@acme.ai"));
        assert_eq!(c.email_confidence.as_deref(), Some("github:commit"));
        assert_eq!(
            c.linkedin.as_deref(),
            Some("https://www.linkedin.com/in/benortiz")
        );
        assert_eq!(c.x.as_deref(), Some("https://x.com/benortiz"));

        let c = user_to_candidate(&user, None, false);
        assert_eq!(c.email.as_deref(), Some("ben@gmail.com"));
        assert_eq!(c.email_confidence.as_deref(), Some("github:profile"));
    }
}
