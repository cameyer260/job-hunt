//! Hunter.io free-tier helpers: email pattern guessing, single-email verification, domain search.
//! The API key travels in the query string, so every error message is scrubbed of it.

use crate::contacts::{
    domain_from_website, is_generic_mailbox, name_tokens, normalize_linkedin_url, normalize_x_url,
    title_priority,
};
use crate::http::HttpClient;
use crate::models::ContactCandidate;
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;

const VERIFY_URL: &str = "https://api.hunter.io/v2/email-verifier";
const DOMAIN_SEARCH_URL: &str = "https://api.hunter.io/v2/domain-search";

/// Likely work-email patterns, most common first: `first@`, `first.last@`, `flast@`, `firstl@`.
/// Names are folded to ASCII lowercase with accents, punctuation, honorifics and suffixes removed.
pub fn generate_email_patterns(full_name: &str, domain: &str) -> Vec<String> {
    let Some(domain) = domain_from_website(domain) else {
        return Vec::new();
    };
    let tokens = name_tokens(full_name);
    let Some(first) = tokens.first() else {
        return Vec::new();
    };
    let mut locals = vec![first.clone()];
    if tokens.len() >= 2 {
        let last = tokens.last().expect("len >= 2");
        let f = &first[..1];
        let l = &last[..1];
        locals.push(format!("{first}.{last}"));
        locals.push(format!("{f}{last}"));
        locals.push(format!("{first}{l}"));
    }
    let mut out: Vec<String> = Vec::new();
    for local in locals {
        let email = format!("{local}@{domain}");
        if !out.contains(&email) {
            out.push(email);
        }
    }
    out
}

fn redact(text: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        text.to_string()
    } else {
        text.replace(api_key, "[REDACTED]")
    }
}

fn api_url(base: &str, params: &[(&str, &str)]) -> Result<String> {
    Ok(url::Url::parse_with_params(base, params)?.to_string())
}

async fn hunter_get(http: &HttpClient, url: &str, api_key: &str) -> Result<(u16, String)> {
    let resp = http
        .get_text(url)
        .await
        .map_err(|e| anyhow!(redact(&format!("{e:#}"), api_key)))?;
    Ok((resp.status, resp.body))
}

fn http_error(status: u16, body: &str, api_key: &str) -> anyhow::Error {
    let hint = match status {
        401 => " (API key missing or invalid)",
        403 => " (access forbidden for this key/plan)",
        429 => " (rate limit or monthly quota exhausted)",
        _ => "",
    };
    let snippet: String = body.chars().take(300).collect();
    anyhow!("Hunter HTTP {status}{hint}: {}", redact(&snippet, api_key))
}

#[derive(Debug, Deserialize)]
struct VerifyEnvelope {
    data: Option<VerifyData>,
}

#[derive(Debug, Deserialize)]
struct VerifyData {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

/// Parse a verifier response body; `Some((email, status))` only for `valid` / `accept_all`.
fn parse_verify_response(body: &str, requested: &str) -> Result<Option<(String, String)>> {
    let env: VerifyEnvelope = serde_json::from_str(body)
        .map_err(|e| anyhow!("Unexpected Hunter verifier response: {e}"))?;
    let Some(data) = env.data else {
        return Ok(None);
    };
    let status = data.status.unwrap_or_default().to_ascii_lowercase();
    if status == "valid" || status == "accept_all" {
        let email = data
            .email
            .filter(|e| !e.trim().is_empty())
            .unwrap_or_else(|| requested.to_string());
        Ok(Some((email, status)))
    } else {
        Ok(None)
    }
}

/// Verify one address. Returns `Some((email, status))` when Hunter says `valid` or `accept_all`.
pub async fn verify_email(
    http: &HttpClient,
    email: &str,
    api_key: &str,
) -> Result<Option<(String, String)>> {
    let url = api_url(VERIFY_URL, &[("email", email), ("api_key", api_key)])?;
    let (status, body) = hunter_get(http, &url, api_key).await?;
    match status {
        200 => parse_verify_response(&body, email),
        // 202: verification still running; 222: remote SMTP server gave an unexpected answer.
        202 | 222 => Ok(None),
        s => Err(http_error(s, &body, api_key)),
    }
}

#[derive(Debug, Deserialize)]
struct DomainSearchEnvelope {
    data: Option<DomainSearchData>,
}

#[derive(Debug, Deserialize)]
struct DomainSearchData {
    #[serde(default)]
    emails: Vec<HunterEmail>,
}

#[derive(Debug, Deserialize)]
struct HunterEmail {
    value: Option<String>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    confidence: Option<u32>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    #[serde(default)]
    position: Option<String>,
    #[serde(default)]
    linkedin: Option<String>,
    #[serde(default)]
    twitter: Option<String>,
    #[serde(default)]
    verification: Option<HunterVerification>,
}

#[derive(Debug, Deserialize)]
struct HunterVerification {
    #[serde(default)]
    status: Option<String>,
}

/// Map a domain-search body to candidates, leadership titles first, then by confidence.
fn parse_domain_search(body: &str) -> Result<Vec<ContactCandidate>> {
    let env: DomainSearchEnvelope = serde_json::from_str(body)
        .map_err(|e| anyhow!("Unexpected Hunter domain-search response: {e}"))?;
    let emails = env.data.map(|d| d.emails).unwrap_or_default();

    let mut scored: Vec<(u8, u32, ContactCandidate)> = Vec::new();
    for e in emails {
        let Some(value) = e
            .value
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| v.contains('@'))
        else {
            continue;
        };
        let generic = e.kind.as_deref() == Some("generic") || is_generic_mailbox(&value);
        let name = [e.first_name.as_deref(), e.last_name.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if generic || name.is_empty() {
            continue;
        }
        let title = e.position.unwrap_or_default().trim().to_string();
        let confidence = e.confidence.unwrap_or(0);
        let verified = e
            .verification
            .and_then(|v| v.status)
            .filter(|s| s == "valid")
            .is_some();
        let email_confidence = if verified {
            "hunter:valid".to_string()
        } else {
            format!("hunter:{confidence}")
        };
        scored.push((
            title_priority(&title),
            confidence,
            ContactCandidate {
                name,
                title,
                email: Some(value),
                email_confidence: Some(email_confidence),
                linkedin: e.linkedin.as_deref().and_then(normalize_linkedin_url),
                x: e.twitter.as_deref().and_then(normalize_x_url),
                bio: None,
                source: "hunter".into(),
            },
        ));
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    Ok(scored.into_iter().map(|(_, _, c)| c).collect())
}

/// Hunter Domain Search: named people at `domain`, Founder/CEO/CTO/VP Eng/Head of Eng/EM first.
pub async fn domain_search(
    http: &HttpClient,
    domain: &str,
    api_key: &str,
) -> Result<Vec<ContactCandidate>> {
    let Some(domain) = domain_from_website(domain) else {
        bail!("Hunter domain search needs a company domain");
    };
    let url = api_url(
        DOMAIN_SEARCH_URL,
        &[("domain", &domain), ("api_key", api_key)],
    )?;
    let (status, body) = hunter_get(http, &url, api_key).await?;
    if status != 200 {
        return Err(http_error(status, &body, api_key));
    }
    parse_domain_search(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_basic() {
        assert_eq!(
            generate_email_patterns("Jane Doe", "acme.ai"),
            vec![
                "jane@acme.ai",
                "jane.doe@acme.ai",
                "jdoe@acme.ai",
                "janed@acme.ai"
            ]
        );
    }

    #[test]
    fn patterns_strip_accents_punctuation_and_affixes() {
        assert_eq!(
            generate_email_patterns("Dr. José O'Brien-Núñez Jr.", "https://www.Acme.io/team"),
            vec![
                "jose@acme.io",
                "jose.obriennunez@acme.io",
                "jobriennunez@acme.io",
                "joseo@acme.io"
            ]
        );
    }

    #[test]
    fn patterns_use_first_and_last_tokens_only() {
        let p = generate_email_patterns("Mary Ann Smith", "acme.com");
        assert_eq!(p[1], "mary.smith@acme.com");
        assert_eq!(p[2], "msmith@acme.com");
    }

    #[test]
    fn patterns_single_name_and_bad_inputs() {
        assert_eq!(
            generate_email_patterns("Cher", "acme.com"),
            vec!["cher@acme.com"]
        );
        assert!(generate_email_patterns("", "acme.com").is_empty());
        assert!(generate_email_patterns("Jane Doe", "").is_empty());
        assert!(generate_email_patterns("(nickname) ,", "acme.com").is_empty());
    }

    #[test]
    fn verify_response_accepts_valid_and_accept_all_only() {
        let ok = r#"{"data":{"email":"jane@acme.ai","status":"valid","score":96}}"#;
        assert_eq!(
            parse_verify_response(ok, "jane@acme.ai").unwrap(),
            Some(("jane@acme.ai".into(), "valid".into()))
        );
        let catch_all = r#"{"data":{"status":"accept_all"}}"#;
        assert_eq!(
            parse_verify_response(catch_all, "x@acme.ai").unwrap(),
            Some(("x@acme.ai".into(), "accept_all".into()))
        );
        for status in ["invalid", "unknown", "webmail", "disposable"] {
            let body = format!(r#"{{"data":{{"email":"j@acme.ai","status":"{status}"}}}}"#);
            assert_eq!(parse_verify_response(&body, "j@acme.ai").unwrap(), None);
        }
    }

    #[test]
    fn domain_search_prioritizes_leadership_and_skips_generic() {
        let body = r#"{"data":{"domain":"acme.ai","emails":[
            {"value":"info@acme.ai","type":"generic","confidence":99},
            {"value":"sam@acme.ai","type":"personal","confidence":95,"first_name":"Sam","last_name":"Lee","position":"Account Executive"},
            {"value":"pat@acme.ai","type":"personal","confidence":80,"first_name":"Pat","last_name":"Kim","position":"VP Engineering","linkedin":"https://www.linkedin.com/in/patkim","twitter":"patkim"},
            {"value":"ava@acme.ai","type":"personal","confidence":70,"first_name":"Ava","last_name":"Chen","position":"Co-founder & CEO","verification":{"status":"valid"}},
            {"value":"x@acme.ai","type":"personal","confidence":60}
        ]}}"#;
        let out = parse_domain_search(body).unwrap();
        let names: Vec<_> = out.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Ava Chen", "Pat Kim", "Sam Lee"]);
        assert_eq!(out[0].email_confidence.as_deref(), Some("hunter:valid"));
        assert_eq!(out[1].email_confidence.as_deref(), Some("hunter:80"));
        assert_eq!(
            out[1].linkedin.as_deref(),
            Some("https://www.linkedin.com/in/patkim")
        );
        assert_eq!(out[1].x.as_deref(), Some("https://x.com/patkim"));
    }

    #[test]
    fn errors_never_leak_api_key() {
        let err = http_error(
            401,
            r#"{"errors":[{"details":"bad key SECRET123"}]}"#,
            "SECRET123",
        );
        let msg = err.to_string();
        assert!(!msg.contains("SECRET123"));
        assert!(msg.contains("[REDACTED]"));
        assert!(msg.contains("API key"));
    }
}
