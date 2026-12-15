//! Apollo.io People Search: company domain + leadership titles → name, title, LinkedIn, email.

use crate::contacts::{
    domain_from_website, normalize_linkedin_url, normalize_x_url, title_priority,
};
use crate::http::HttpClient;
use crate::models::ContactCandidate;
use anyhow::{anyhow, bail, Result};
use reqwest::header::{HeaderMap, HeaderValue, CACHE_CONTROL};
use serde::Deserialize;

const PEOPLE_SEARCH_URL: &str = "https://api.apollo.io/api/v1/mixed_people/search";
pub const TARGET_TITLES: &[&str] = &[
    "Co-Founder",
    "Founder",
    "CTO",
    "Chief Technology Officer",
    "VP Engineering",
    "Head of Engineering",
    "Engineering Manager",
];

pub fn build_search_body(domain: &str) -> serde_json::Value {
    serde_json::json!({
        "q_organization_domains": domain,
        // Newer API revisions read the list form; unknown keys are ignored by older ones.
        "q_organization_domains_list": [domain],
        "person_titles": TARGET_TITLES,
        "page": 1,
        "per_page": 5,
    })
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    people: Vec<ApolloPerson>,
    #[serde(default)]
    contacts: Vec<ApolloPerson>,
}

#[derive(Debug, Deserialize)]
struct ApolloPerson {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_status: Option<String>,
    #[serde(default)]
    linkedin_url: Option<String>,
    #[serde(default)]
    twitter_url: Option<String>,
    #[serde(default)]
    headline: Option<String>,
}

/// Apollo returns placeholders like `email_not_unlocked@domain.com` for locked emails.
fn usable_email(email: Option<String>) -> Option<String> {
    email
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| e.contains('@') && !e.contains("not_unlocked") && !e.contains("notunlocked"))
}

fn parse_people(body: &str) -> Result<Vec<ContactCandidate>> {
    let resp: SearchResponse = serde_json::from_str(body)
        .map_err(|e| anyhow!("Unexpected Apollo people-search response: {e}"))?;
    let mut out: Vec<ContactCandidate> = resp
        .people
        .into_iter()
        .chain(resp.contacts)
        .filter_map(|p| {
            let name = p
                .name
                .filter(|n| !n.trim().is_empty())
                .or_else(|| {
                    let joined = [p.first_name.as_deref(), p.last_name.as_deref()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ");
                    Some(joined).filter(|j| !j.trim().is_empty())
                })?
                .trim()
                .to_string();
            let email = usable_email(p.email);
            let email_confidence = email.as_ref().map(|_| {
                format!(
                    "apollo:{}",
                    p.email_status
                        .as_deref()
                        .unwrap_or("unknown")
                        .replace(' ', "_")
                )
            });
            Some(ContactCandidate {
                name,
                title: p.title.unwrap_or_default().trim().to_string(),
                email,
                email_confidence,
                linkedin: p.linkedin_url.as_deref().and_then(normalize_linkedin_url),
                x: p.twitter_url.as_deref().and_then(normalize_x_url),
                bio: p.headline.filter(|h| !h.trim().is_empty()),
                source: "apollo".into(),
            })
        })
        .collect();
    out.sort_by_key(|c| (title_priority(&c.title), c.email.is_none()));
    Ok(out)
}

pub async fn people_search(
    http: &HttpClient,
    domain: &str,
    api_key: &str,
) -> Result<Vec<ContactCandidate>> {
    let Some(domain) = domain_from_website(domain) else {
        bail!("Apollo people search needs a company domain");
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        "X-Api-Key",
        HeaderValue::from_str(api_key.trim())
            .map_err(|_| anyhow!("Apollo API key has invalid characters"))?,
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));

    let resp = http
        .post_json_with_headers(PEOPLE_SEARCH_URL, &build_search_body(&domain), headers)
        .await?;
    match resp.status {
        200 => parse_people(&resp.body),
        s => {
            let hint = match s {
                401 => " (API key missing or invalid)",
                403 => " (people search not available for this key/plan)",
                422 => " (request rejected; check plan limits)",
                429 => " (rate limit or credits exhausted)",
                _ => "",
            };
            let snippet: String = resp.body.chars().take(300).collect();
            bail!(
                "Apollo HTTP {s}{hint}: {}",
                snippet.replace(api_key, "[REDACTED]")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_body_filters_domain_titles_and_page_size() {
        let body = build_search_body("acme.ai");
        assert_eq!(body["q_organization_domains"], "acme.ai");
        assert_eq!(body["per_page"], 5);
        let titles: Vec<&str> = body["person_titles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for t in [
            "Co-Founder",
            "CTO",
            "VP Engineering",
            "Head of Engineering",
            "Engineering Manager",
        ] {
            assert!(titles.contains(&t), "missing {t}");
        }
    }

    #[test]
    fn parses_people_and_drops_locked_emails() {
        let body = r#"{"people":[
            {"name":"Sam Lee","title":"Engineering Manager","email":"email_not_unlocked@domain.com","linkedin_url":"http://www.linkedin.com/in/samlee"},
            {"first_name":"Ava","last_name":"Chen","title":"Co-Founder & CTO","email":"ava@acme.ai","email_status":"verified","twitter_url":"https://twitter.com/avachen","headline":"Building Acme"}
        ],"contacts":[]}"#;
        let out = parse_people(body).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "Ava Chen");
        assert_eq!(out[0].email.as_deref(), Some("ava@acme.ai"));
        assert_eq!(out[0].email_confidence.as_deref(), Some("apollo:verified"));
        assert_eq!(out[0].x.as_deref(), Some("https://x.com/avachen"));
        assert_eq!(out[0].bio.as_deref(), Some("Building Acme"));
        assert_eq!(out[1].name, "Sam Lee");
        assert_eq!(out[1].email, None);
        assert_eq!(
            out[1].linkedin.as_deref(),
            Some("https://www.linkedin.com/in/samlee")
        );
    }

    #[test]
    fn empty_or_unexpected_bodies() {
        assert!(parse_people(r#"{"people":[]}"#).unwrap().is_empty());
        assert!(parse_people("<html>error</html>").is_err());
    }
}
