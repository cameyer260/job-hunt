use crate::config::FiltersConfig;
use crate::http::HttpClient;
use crate::models::{ContactCandidate, RawPosting, RawStartupLead, SourceResult};
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Instant;
use url::Url;

const SNAPSHOT_URL: &str = "https://yc-oss.github.io/api/companies/all.json";
const SOURCE: &str = "yc_directory";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct YcCompany {
    pub name: String,
    pub slug: String,
    pub website: String,
    pub all_locations: String,
    pub one_liner: String,
    pub long_description: String,
    pub team_size: Option<u32>,
    pub batch: String,
    pub industry: String,
    pub subindustry: String,
    pub status: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct YcEnrichment {
    pub slug: String,
    pub name: String,
    pub website: Option<String>,
    pub one_liner: Option<String>,
    pub long_description: Option<String>,
    pub team_size: Option<u32>,
    pub batch: Option<String>,
    pub linkedin: Option<String>,
    pub x: Option<String>,
    pub github: Option<String>,
    pub founders: Vec<ContactCandidate>,
    pub intern_postings: Vec<RawPosting>,
}

#[derive(Debug, Default)]
pub struct YcIndex {
    pub companies: Vec<YcCompany>,
    by_name: HashMap<String, usize>,
    by_domain: HashMap<String, usize>,
}

/// First non-empty string among `keys`.
fn string_field(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

fn number_field(v: &Value, keys: &[&str]) -> Option<u32> {
    keys.iter().filter_map(|k| v.get(*k)).find_map(|n| {
        n.as_u64()
            .or_else(|| n.as_str().and_then(|s| s.trim().parse().ok()))
            .and_then(|n| u32::try_from(n).ok())
    })
}

/// Lowercased alphanumerics with trailing legal suffixes removed: `"Acme, Inc."` -> `"acme"`.
fn normalize_name(name: &str) -> String {
    let lower = name.to_lowercase();
    let mut words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    while words.len() > 1
        && matches!(
            words.last(),
            Some(&("inc" | "llc" | "ltd" | "corp" | "corporation" | "co" | "incorporated"))
        )
    {
        words.pop();
    }
    words.concat()
}

/// Registrable-ish host for matching; shared hosting/social domains never identify a company.
fn normalize_domain(website: &str) -> Option<String> {
    let website = website.trim();
    if website.is_empty() {
        return None;
    }
    let with_scheme = if website.contains("://") {
        website.to_string()
    } else {
        format!("https://{website}")
    };
    let host = Url::parse(&with_scheme).ok()?.host_str()?.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    const SHARED: &[&str] = &[
        "github.com",
        "linkedin.com",
        "twitter.com",
        "x.com",
        "ycombinator.com",
        "notion.site",
        "google.com",
        "apps.apple.com",
        "youtube.com",
    ];
    let shared = SHARED
        .iter()
        .any(|s| host == *s || host.ends_with(&format!(".{s}")));
    (host.contains('.') && !shared).then_some(host)
}

/// Batch year from `"W24"`, `"X25"`, `"Winter 2025"`, `"Spring 2025"`, etc.
fn batch_year(batch: &str) -> Option<u32> {
    static LONG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:yc\s*)?(?:winter|summer|fall|spring)\s*(20\d{2})$").unwrap()
    });
    static SHORT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(?:yc\s*)?(?:W|S|F|X|P|IK)(\d{2})$").unwrap());
    let batch = batch.trim();
    if let Some(c) = LONG.captures(batch) {
        return c[1].parse().ok();
    }
    SHORT
        .captures(batch)
        .and_then(|c| c[1].parse::<u32>().ok())
        .map(|y| 2000 + y)
}

fn is_software_relevant(co: &YcCompany) -> bool {
    static PHYSICAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(biotech|biotechnology|therapeutics|pharma|pharmaceuticals?|drug discovery|medical devices?|diagnostics|hard ?ware|semiconductors?|agriculture|food and beverage|consumer goods|apparel|cosmetics)\b")
            .unwrap()
    });
    // Overrides PHYSICAL so cyber / cloud / infra / enterprise-systems / data startups serving
    // physical, industrial, or energy domains are kept for every target track.
    static SOFTWARE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(software|saas|ai|artificial intelligence|machine learning|platform|developer tools|developers?|api|apps?|data|cloud|security|cybersecurity|devops|infrastructure|data cent(?:er|re)s?|enterprise|erp|analytics|observability|networking|identity)\b")
            .unwrap()
    });
    let text = format!(
        "{} {} {} {} {}",
        co.industry,
        co.subindustry,
        co.tags.join(" "),
        co.one_liner,
        co.long_description
    );
    !PHYSICAL.is_match(&text) || SOFTWARE.is_match(&text)
}

fn is_pure_software_ai_yc(co: &YcCompany) -> bool {
    static ADJACENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(biotech|healthcare|health care|therapeutics|medical|hardware|robotics|climate|energy|aerospace|space|manufacturing|logistics|real estate|construction|agriculture)\b")
            .unwrap()
    });
    static PURE_SW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(b2b|saas|developer tools|ai|artificial intelligence|engineering, product and design|infrastructure|security|cybersecurity|cloud|data|api|analytics|devops|observability|identity|networking|enterprise|erp)\b")
            .unwrap()
    });
    let text = format!(
        "{} {} {} {}",
        co.industry,
        co.subindustry,
        co.tags.join(" "),
        co.one_liner
    );
    !ADJACENT.is_match(&text) && PURE_SW.is_match(&text)
}

impl YcIndex {
    pub fn from_json(body: &str) -> Result<Self> {
        let entries: Vec<Value> =
            serde_json::from_str(body).context("SCHEMA: yc-oss all.json is not a JSON array")?;
        let mut index = Self::default();
        for v in &entries {
            let Some(name) = string_field(v, &["name"]) else {
                continue;
            };
            let get = |key: &str| string_field(v, &[key]).unwrap_or_default();
            index.insert(YcCompany {
                name,
                slug: get("slug"),
                website: get("website"),
                all_locations: get("all_locations"),
                one_liner: get("one_liner"),
                long_description: get("long_description"),
                team_size: number_field(v, &["team_size"]),
                batch: get("batch"),
                industry: get("industry"),
                subindustry: get("subindustry"),
                status: get("status"),
                tags: v["tags"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
        if index.companies.is_empty() && !entries.is_empty() {
            bail!("SCHEMA: no yc-oss entry has a `name` field");
        }
        Ok(index)
    }

    fn insert(&mut self, company: YcCompany) {
        let i = self.companies.len();
        let name = normalize_name(&company.name);
        let domain = normalize_domain(&company.website);
        let active = company.status.eq_ignore_ascii_case("active");
        self.companies.push(company);
        // On collisions an Active company wins over a dead namesake.
        let companies = &self.companies;
        let claim = |map: &mut HashMap<String, usize>, key: String| {
            let slot = map.entry(key).or_insert(i);
            if active && !companies[*slot].status.eq_ignore_ascii_case("active") {
                *slot = i;
            }
        };
        if !name.is_empty() {
            claim(&mut self.by_name, name);
        }
        if let Some(d) = domain {
            claim(&mut self.by_domain, d);
        }
    }

    pub fn lookup(&self, company: &str, website: Option<&str>) -> Option<&YcCompany> {
        website
            .and_then(normalize_domain)
            .and_then(|d| self.by_domain.get(&d))
            .or_else(|| self.by_name.get(&normalize_name(company)))
            .map(|&i| &self.companies[i])
    }

    pub fn recent_leads(&self, filters: &FiltersConfig) -> Vec<RawStartupLead> {
        self.companies
            .iter()
            .filter(|co| co.status.eq_ignore_ascii_case("active"))
            .filter(|co| batch_year(&co.batch).is_some_and(|y| y >= filters.yc_min_batch_year))
            .filter(|co| {
                !filters.us_only || crate::pipeline::filter::passes_us_location(&co.all_locations)
            })
            .filter_map(|co| {
                let team = co.team_size?;
                let in_range = (filters.min_team_size..=filters.max_team_size).contains(&team);
                (in_range && is_software_relevant(co)).then(|| {
                    let segs: Vec<&str> = co
                        .all_locations
                        .split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    let city = if filters.us_only {
                        segs.iter()
                            .copied()
                            .find(|seg| crate::pipeline::filter::passes_us_location(seg))
                            .or_else(|| segs.first().copied())
                            .unwrap_or_default()
                    } else {
                        segs.first().copied().unwrap_or_default()
                    }
                    .to_string();
                    RawStartupLead {
                        company: co.name.clone(),
                        website: co.website.clone(),
                        city,
                        stage_or_batch: format!("YC {}", co.batch),
                        team_size: Some(team),
                        signal: format!("YC {} ({team} employees)", co.batch),
                        source: "yc".to_string(),
                        yc_slug: Some(co.slug.clone()),
                        description: [&co.one_liner, &co.long_description]
                            .into_iter()
                            .find(|s| !s.is_empty())
                            .cloned(),
                        sw_ai_focus: Some(is_pure_software_ai_yc(co)),
                        ..Default::default()
                    }
                })
            })
            .collect()
    }
}

fn absolute_url(url: &str, source_label: &str) -> String {
    if url.starts_with('/') {
        let host = if source_label.to_lowercase().contains("workatastartup")
            || source_label.eq_ignore_ascii_case("waas")
        {
            "https://www.workatastartup.com"
        } else {
            "https://www.ycombinator.com"
        };
        format!("{host}{url}")
    } else {
        url.to_string()
    }
}

fn parse_founder(v: &Value, source_label: &str) -> Option<ContactCandidate> {
    Some(ContactCandidate {
        name: string_field(v, &["full_name", "name", "fullName"])?,
        title: string_field(v, &["title"]).unwrap_or_else(|| "Founder".to_string()),
        linkedin: string_field(v, &["linkedin_url", "linkedin", "linkedinUrl"]),
        x: string_field(v, &["twitter_url", "twitterUrl", "twitter"]),
        bio: string_field(v, &["founder_bio", "bio", "founderBio"]),
        source: source_label.to_string(),
        ..Default::default()
    })
}

fn parse_intern_job(
    job: &Value,
    company: &str,
    company_url: &str,
    source_label: &str,
) -> Option<RawPosting> {
    static INTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(interns?|internships?|co-?op)\b").unwrap());
    let title = string_field(job, &["title", "role"])?;
    let is_intern = ["title", "role", "type", "jobType", "job_type"]
        .iter()
        .filter_map(|k| job.get(*k).and_then(Value::as_str))
        .any(|s| INTERN.is_match(s));
    if !is_intern {
        return None;
    }
    let location = string_field(job, &["location", "pretty_location"]);
    let id = job.get("id").and_then(|id| {
        id.as_u64()
            .map(|n| n.to_string())
            .or_else(|| id.as_str().map(str::to_string))
    });
    let url = string_field(job, &["url", "show_path", "applyUrl", "apply_url"])
        .map(|u| absolute_url(&u, source_label))
        .or_else(|| {
            id.as_ref()
                .map(|id| format!("https://www.workatastartup.com/jobs/{id}"))
        })
        .unwrap_or_else(|| company_url.to_string());
    Some(RawPosting {
        source: "yc".to_string(),
        source_id: id,
        company: company.to_string(),
        title,
        remote: location
            .as_deref()
            .map(|l| l.to_lowercase().contains("remote")),
        locations: location.into_iter().collect(),
        url,
        active: true,
        is_visible: true,
        source_is_internship: true,
        ..Default::default()
    })
}

pub fn parse_yc_data_page(html: &str, source_label: &str) -> Result<YcEnrichment> {
    static DATA_PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bdata-page\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
    let captures = DATA_PAGE
        .captures(html)
        .ok_or_else(|| anyhow!("SCHEMA: no data-page attribute on {source_label} page"))?;
    let raw = captures
        .get(1)
        .or_else(|| captures.get(2))
        .map_or("", |m| m.as_str());
    let root: Value = serde_json::from_str(&html_escape::decode_html_entities(raw))
        .with_context(|| format!("SCHEMA: data-page on {source_label} is not valid JSON"))?;
    let props = &root["props"];
    let company = &props["company"];
    if !company.is_object() {
        bail!("SCHEMA: data-page on {source_label} is missing props.company");
    }

    let name = string_field(company, &["name"]).unwrap_or_default();
    let slug = string_field(company, &["slug"]).unwrap_or_default();
    let company_url = format!("https://www.ycombinator.com/companies/{slug}");

    let founders = company["founders"]
        .as_array()
        .or_else(|| props["founders"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|f| parse_founder(f, source_label))
                .collect()
        })
        .unwrap_or_default();

    let intern_postings = [&company["jobs"], &props["jobs"], &props["jobPostings"]]
        .into_iter()
        .filter_map(Value::as_array)
        .find(|a| !a.is_empty())
        .map(|a| {
            a.iter()
                .filter_map(|j| parse_intern_job(j, &name, &company_url, source_label))
                .collect()
        })
        .unwrap_or_default();

    Ok(YcEnrichment {
        website: string_field(company, &["website", "url"]),
        one_liner: string_field(company, &["one_liner", "oneLiner"]),
        long_description: string_field(company, &["long_description", "longDescription", "description"]),
        team_size: number_field(company, &["team_size", "teamSize"]),
        batch: string_field(company, &["batch_name", "batch"]),
        linkedin: string_field(company, &["linkedin_url", "linkedinUrl"]),
        x: string_field(company, &["twitter_url", "twitterUrl"]),
        github: string_field(company, &["github_url", "githubUrl"]),
        slug,
        name,
        founders,
        intern_postings,
    })
}

pub async fn load_yc_index(http: &HttpClient) -> (Option<YcIndex>, SourceResult) {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    let resp = match http.get_cached(SNAPSHOT_URL).await {
        Ok(r) => r,
        Err(e) => {
            return (
                None,
                SourceResult::failed(SOURCE, None, elapsed(), format!("{e:#}")),
            )
        }
    };
    if resp.status != 200 {
        let error = format!("HTTP {} for {SNAPSHOT_URL}", resp.status);
        return (
            None,
            SourceResult::failed(SOURCE, Some(resp.status), elapsed(), error),
        );
    }
    match YcIndex::from_json(&resp.body) {
        Ok(index) => {
            let count = index.companies.len();
            let result = SourceResult::ok(SOURCE, Some(resp.status), count, count, elapsed());
            (Some(index), result)
        }
        Err(e) => (
            None,
            SourceResult::failed(SOURCE, Some(resp.status), elapsed(), format!("{e:#}")),
        ),
    }
}

async fn fetch_data_page(http: &HttpClient, url: &str, label: &str) -> Result<YcEnrichment> {
    let resp = http.get_text(url).await?;
    if resp.status != 200 {
        bail!("HTTP {} for {url}", resp.status);
    }
    parse_yc_data_page(&resp.body, label)
}

/// Fill gaps in `base` from `extra`, combining founders and intern postings without duplicates.
fn merge(mut base: YcEnrichment, extra: YcEnrichment) -> YcEnrichment {
    if base.name.is_empty() {
        base.name = extra.name;
    }
    if base.slug.is_empty() {
        base.slug = extra.slug;
    }
    base.website = base.website.or(extra.website);
    base.one_liner = base.one_liner.or(extra.one_liner);
    base.long_description = base.long_description.or(extra.long_description);
    base.team_size = base.team_size.or(extra.team_size);
    base.batch = base.batch.or(extra.batch);
    base.linkedin = base.linkedin.or(extra.linkedin);
    base.x = base.x.or(extra.x);
    base.github = base.github.or(extra.github);

    for founder in extra.founders {
        match base
            .founders
            .iter_mut()
            .find(|f| f.name.eq_ignore_ascii_case(&founder.name))
        {
            Some(f) => {
                f.linkedin = f.linkedin.take().or(founder.linkedin);
                f.x = f.x.take().or(founder.x);
                f.bio = f.bio.take().or(founder.bio);
            }
            None => base.founders.push(founder),
        }
    }

    // The two sites link the same job differently, so dedupe by title.
    let titles: HashSet<String> = base
        .intern_postings
        .iter()
        .map(|p| p.title.to_lowercase())
        .collect();
    base.intern_postings.extend(
        extra
            .intern_postings
            .into_iter()
            .filter(|p| !titles.contains(&p.title.to_lowercase())),
    );
    base
}

pub async fn enrich_from_yc_pages(http: &HttpClient, slug: &str) -> Result<YcEnrichment> {
    if slug.is_empty()
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        bail!("Invalid YC slug: {slug:?}");
    }
    let yc_url = format!("https://www.ycombinator.com/companies/{slug}");
    let waas_url = format!("https://www.workatastartup.com/companies/{slug}");

    let yc = fetch_data_page(http, &yc_url, "ycombinator").await;
    let needs_waas = match &yc {
        Ok(e) => e.founders.is_empty() || e.intern_postings.is_empty(),
        Err(_) => true,
    };
    if !needs_waas {
        return yc;
    }
    let waas = fetch_data_page(http, &waas_url, "workatastartup").await;
    let mut enrichment = match (yc, waas) {
        (Ok(a), Ok(b)) => merge(a, b),
        (Ok(a), Err(_)) => a,
        (Err(_), Ok(b)) => b,
        (Err(a), Err(b)) => bail!("YC enrichment failed for {slug}: {a:#}; {b:#}"),
    };
    if enrichment.slug.is_empty() {
        enrichment.slug = slug.to_string();
    }
    Ok(enrichment)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &str = r#"[
      {"name":"Acme, Inc.","slug":"acme","website":"https://www.acme.dev/","all_locations":"San Francisco, CA, USA; Remote",
       "one_liner":"Developer tools","team_size":20,"batch":"Winter 2025","status":"Active","tags":["SaaS"]},
      {"name":"Tiny","slug":"tiny","website":null,"all_locations":null,"one_liner":null,"long_description":null,
       "team_size":null,"batch":null,"status":null,"tags":null},
      {"name":"OldCo","slug":"oldco","team_size":30,"batch":"S21","status":"Active"},
      {"name":"BigCo","slug":"bigco","team_size":900,"batch":"W24","status":"Active"},
      {"name":"DeadCo","slug":"deadco","team_size":30,"batch":"W24","status":"Inactive"},
      {"name":"CureCo","slug":"cureco","team_size":30,"batch":"F25","status":"Active","subindustry":"Healthcare -> Therapeutics"}
    ]"#;

    #[test]
    fn batch_years() {
        for (batch, year) in [
            ("W24", 2024),
            ("S24", 2024),
            ("F24", 2024),
            ("X25", 2025),
            ("W26", 2026),
            ("F26", 2026),
            ("Winter 2025", 2025),
            ("Summer 2025", 2025),
            ("Fall 2025", 2025),
            ("Spring 2025", 2025),
            ("YC S25", 2025),
        ] {
            assert_eq!(batch_year(batch), Some(year), "{batch}");
        }
        assert_eq!(batch_year("Unspecified"), None);
        assert_eq!(batch_year(""), None);
    }

    #[test]
    fn indexes_and_looks_up() {
        let index = YcIndex::from_json(SNAPSHOT).unwrap();
        assert_eq!(index.companies.len(), 6);
        assert_eq!(index.lookup("ACME", None).unwrap().slug, "acme");
        assert_eq!(
            index.lookup("Something Else", Some("acme.dev/about")).unwrap().slug,
            "acme"
        );
        assert!(index.lookup("Nope", Some("https://github.com/nope")).is_none());
        assert!(YcIndex::from_json("{}").is_err());
    }

    #[test]
    fn recent_leads_apply_filters() {
        let leads = YcIndex::from_json(SNAPSHOT)
            .unwrap()
            .recent_leads(&FiltersConfig::default());
        assert_eq!(leads.len(), 1);
        let lead = &leads[0];
        assert_eq!(lead.yc_slug.as_deref(), Some("acme"));
        assert_eq!(lead.stage_or_batch, "YC Winter 2025");
        assert_eq!(lead.signal, "YC Winter 2025 (20 employees)");
        assert_eq!(lead.city, "San Francisco, CA, USA");

        // Multi-office YC startup listing an international office first keeps its US office.
        let intl_and_dual = r#"[
          {"name":"BerlinCo","slug":"berlinco","all_locations":"Berlin, Germany","one_liner":"AI","team_size":20,"batch":"W25","status":"Active"},
          {"name":"DualCo","slug":"dualco","all_locations":"London, UK; New York, NY, USA","one_liner":"AI","team_size":20,"batch":"W25","status":"Active"}
        ]"#;
        let idx = YcIndex::from_json(intl_and_dual).unwrap();
        let us_leads = idx.recent_leads(&FiltersConfig::default());
        assert_eq!(us_leads.len(), 1);
        assert_eq!(us_leads[0].company, "DualCo");
        assert_eq!(us_leads[0].city, "New York, NY, USA");

        let all_leads = idx.recent_leads(&FiltersConfig {
            us_only: false,
            ..FiltersConfig::default()
        });
        assert_eq!(all_leads.len(), 2);
    }

    #[test]
    fn parses_escaped_data_page() {
        let html = r#"<html><div id="app" data-page="{&quot;component&quot;:&quot;X&quot;,&quot;props&quot;:{&quot;company&quot;:{
            &quot;name&quot;:&quot;Acme&quot;,&quot;slug&quot;:&quot;acme&quot;,&quot;team_size&quot;:12,&quot;batch_name&quot;:&quot;W25&quot;,
            &quot;one_liner&quot;:&quot;Tools &amp; things&quot;,&quot;github_url&quot;:&quot;https://github.com/acme&quot;,
            &quot;founders&quot;:[{&quot;full_name&quot;:&quot;Jane O&#39;Neil&quot;,&quot;title&quot;:&quot;CEO&quot;,&quot;founder_bio&quot;:&quot;Hi&quot;,&quot;linkedin_url&quot;:&quot;https://linkedin.com/in/jane&quot;}],
            &quot;jobs&quot;:[{&quot;id&quot;:7,&quot;title&quot;:&quot;Software Engineer Intern&quot;,&quot;location&quot;:&quot;Remote&quot;,&quot;url&quot;:&quot;/companies/acme/jobs/7&quot;},
                          {&quot;id&quot;:8,&quot;title&quot;:&quot;Internal Tools Engineer&quot;}]}}}"></div></html>"#;
        let e = parse_yc_data_page(html, "ycombinator").unwrap();
        assert_eq!(e.name, "Acme");
        assert_eq!(e.team_size, Some(12));
        assert_eq!(e.batch.as_deref(), Some("W25"));
        assert_eq!(e.one_liner.as_deref(), Some("Tools & things"));
        assert_eq!(e.founders[0].name, "Jane O'Neil");
        assert_eq!(e.founders[0].bio.as_deref(), Some("Hi"));
        assert_eq!(e.intern_postings.len(), 1);
        let job = &e.intern_postings[0];
        assert_eq!(job.url, "https://www.ycombinator.com/companies/acme/jobs/7");
        assert_eq!(job.remote, Some(true));
        assert!(job.source_is_internship && job.active);
    }

    #[test]
    fn missing_data_page_is_schema_error() {
        let err = parse_yc_data_page("<html></html>", "yc").unwrap_err();
        assert!(err.to_string().contains("SCHEMA"));
    }

    #[test]
    fn merge_combines_without_duplicates() {
        let founder = |name: &str, x: Option<&str>| ContactCandidate {
            name: name.into(),
            x: x.map(Into::into),
            ..Default::default()
        };
        let a = YcEnrichment {
            founders: vec![founder("Jane", None)],
            ..Default::default()
        };
        let b = YcEnrichment {
            website: Some("https://a.com".into()),
            founders: vec![founder("jane", Some("x.com/jane")), founder("Bob", None)],
            ..Default::default()
        };
        let m = merge(a, b);
        assert_eq!(m.founders.len(), 2);
        assert_eq!(m.founders[0].x.as_deref(), Some("x.com/jane"));
        assert_eq!(m.website.as_deref(), Some("https://a.com"));
    }

    fn company(industry: &str, subindustry: &str, tags: &[&str], one_liner: &str) -> YcCompany {
        YcCompany {
            name: "Co".into(),
            industry: industry.into(),
            subindustry: subindustry.into(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            one_liner: one_liner.into(),
            ..Default::default()
        }
    }

    #[test]
    fn keeps_cyber_cloud_infra_startups_in_physical_domains() {
        for co in [
            company("Industrials", "Industrials -> Energy", &["Hardware", "Cybersecurity"], "Protects power-grid substations from intrusions"),
            company("", "", &["Hardware"], "Observability and DevOps for GPU server racks"),
            company("", "Semiconductors", &[], "Infrastructure-as-code for chip fab networking"),
            company("", "", &["Hardware", "Identity"], "Passwordless keys for factory floors"),
            company("Industrials", "", &["Hardware"], "ERP for contract manufacturers"),
            company("", "", &["Hardware"], "Liquid cooling controls for data centres"),
            company("", "", &["Hardware"], "Enterprise fleet security for rugged tablets"),
            company("", "", &["Hardware"], "Production analytics for CNC shops"),
        ] {
            assert!(is_software_relevant(&co), "{co:?}");
        }
        // Wet-lab / physical-only companies with no software signal are still dropped.
        assert!(!is_software_relevant(&company(
            "Healthcare",
            "Healthcare -> Therapeutics",
            &["Biotech"],
            "Gene therapies for rare diseases"
        )));
        assert!(!is_software_relevant(&company("", "", &["Hardware"], "Ergonomic office chairs")));
    }

    #[test]
    fn pure_software_flag_covers_security_and_infra_tracks() {
        for co in [
            company("", "", &["Cybersecurity"], "Identity threat detection"),
            company("", "", &["Observability"], "Tracing for Kubernetes clusters"),
            company("", "", &["ERP"], "Close-the-books automation"),
            company("", "", &["Networking"], "Zero-trust mesh for remote teams"),
        ] {
            assert!(is_pure_software_ai_yc(&co), "{co:?}");
        }
        // Adjacent-industry security startups are kept but not boosted as pure software.
        assert!(!is_pure_software_ai_yc(&company(
            "Industrials",
            "Industrials -> Energy",
            &["Cybersecurity"],
            "Grid intrusion detection"
        )));
    }

    #[test]
    fn recent_leads_keep_cyber_hardware_startup() {
        let snapshot = r#"[
          {"name":"GridShield","slug":"gridshield","all_locations":"Austin, TX, USA","industry":"Industrials",
           "tags":["Hardware","Cybersecurity"],"one_liner":"OT intrusion detection for substations",
           "team_size":15,"batch":"W25","status":"Active"},
          {"name":"ChairCo","slug":"chairco","all_locations":"Austin, TX, USA","tags":["Hardware"],
           "one_liner":"Ergonomic office chairs","team_size":15,"batch":"W25","status":"Active"}
        ]"#;
        let leads = YcIndex::from_json(snapshot)
            .unwrap()
            .recent_leads(&FiltersConfig::default());
        assert_eq!(leads.len(), 1);
        assert_eq!(leads[0].company, "GridShield");
        assert_eq!(leads[0].sw_ai_focus, Some(false));
    }
}
