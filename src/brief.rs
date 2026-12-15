//! Outreach brief generation: company context (site crawl, no AI) + `profile.md` + lead data →
//! headless AI brief → `outreach/<slug>.md` (atomic write) → lead `brief_path` / `status`.

use crate::ai::prompts::build_brief_prompt;
use crate::ai::{truncate_chars, LlmRequest, LlmRunner, TaskKind};
use crate::config::AiStageConfig;
use crate::contacts::site_crawler::{crawl_company_site, SiteCrawlResult};
use crate::http::HttpClient;
use crate::models::OutreachLead;
use crate::storage;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Slug used for `outreach/<slug>.md`: the YC slug when known, else the sanitized company name.
pub fn brief_slug(lead: &OutreachLead) -> String {
    if lead.yc_slug.trim().is_empty() {
        storage::sanitize_slug(&lead.company)
    } else {
        storage::sanitize_slug(&lead.yc_slug)
    }
}

/// Concise company context for the brief prompt (website facts only; lead data is added by the
/// prompt builder).
pub fn build_company_context(lead: &OutreachLead, crawl: &SiteCrawlResult) -> String {
    let mut s = String::new();
    if lead.website.trim().is_empty() {
        s.push_str(
            "No website on file for this company; rely on the lead data and flag unknowns.\n",
        );
    } else if crawl.pages_fetched.is_empty() {
        s.push_str(&format!(
            "The website ({}) could not be fetched; rely on the lead data and flag unknowns.\n",
            lead.website.trim()
        ));
    }
    if !crawl.product_summary.trim().is_empty() {
        s.push_str(&format!(
            "Product summary (from website): {}\n",
            crawl.product_summary.trim()
        ));
    }
    if !crawl.contacts.is_empty() {
        s.push_str("People named on the website:\n");
        for c in crawl.contacts.iter().take(6) {
            let title = if c.title.is_empty() {
                "role unknown"
            } else {
                &c.title
            };
            s.push_str(&format!("- {} — {}\n", c.name, title));
        }
    }
    let mut links: Vec<String> = Vec::new();
    if let Some(org) = &crawl.github_org {
        links.push(format!("GitHub: https://github.com/{org}"));
    }
    links.extend(
        crawl
            .linkedin_urls
            .iter()
            .take(4)
            .map(|l| format!("LinkedIn: {l}")),
    );
    links.extend(crawl.x_urls.iter().take(3).map(|x| format!("X: {x}")));
    if !links.is_empty() {
        s.push_str("Public links:\n");
        for l in links {
            s.push_str(&format!("- {l}\n"));
        }
    }
    if !crawl.raw_excerpt.trim().is_empty() {
        s.push_str("\nWebsite excerpt (homepage / about / team):\n");
        s.push_str(crawl.raw_excerpt.trim());
        s.push('\n');
    }
    s.trim().to_string()
}

/// Strip a wrapping ```markdown fence if the model put the whole brief in one.
fn clean_markdown(raw: &str) -> String {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("```") {
        if let Some(nl) = rest.find('\n') {
            let info = rest[..nl].trim().to_ascii_lowercase();
            let body = &rest[nl + 1..];
            if matches!(info.as_str(), "" | "md" | "markdown") {
                if let Some(inner) = body.trim_end().strip_suffix("```") {
                    return format!("{}\n", inner.trim());
                }
            }
        }
    }
    format!("{t}\n")
}

pub async fn generate_brief(
    http: &HttpClient,
    lead: &mut OutreachLead,
    data_dir: &Path,
    runner: &dyn LlmRunner,
    brief_cfg: &AiStageConfig,
    force: bool,
) -> Result<PathBuf> {
    if lead.company.trim().is_empty() && lead.yc_slug.trim().is_empty() {
        bail!("Cannot generate a brief for a lead without a company name");
    }
    let slug = brief_slug(lead);
    let path = storage::brief_file_path(data_dir, &slug);
    if path.exists() && !force {
        if lead.brief_path.trim().is_empty() {
            lead.brief_path = storage::brief_relative_path(&slug);
        }
        return Ok(path);
    }

    let profile = storage::read_profile(data_dir).with_context(|| {
        format!(
            "Outreach briefs need your candidate profile: create {} with your education, \
             experience, projects, tech stack, and links",
            data_dir.join(storage::PROFILE_FILE).display()
        )
    })?;
    if profile.trim().is_empty() {
        bail!(
            "{} is empty; add your education, experience, projects, and stack first",
            data_dir.join(storage::PROFILE_FILE).display()
        );
    }

    // Raw website context only (no AI call) — the brief call does the reasoning.
    let crawl = crawl_company_site(http, &lead.company, &lead.website, None, brief_cfg).await;
    for w in &crawl.warnings {
        tracing::warn!(company = %lead.company, "{w}");
    }
    let context = build_company_context(lead, &crawl);

    let (system_prompt, user_prompt) = build_brief_prompt(lead, &profile, &context);
    let req = LlmRequest {
        system_prompt,
        user_prompt,
        json_schema: None,
        task_kind: TaskKind::Brief,
    };
    let raw = runner.run(&req, brief_cfg).await.with_context(|| {
        format!(
            "AI brief generation failed for {} ({} / {})",
            lead.company, brief_cfg.harness, brief_cfg.model
        )
    })?;
    let markdown = clean_markdown(&raw);
    if markdown.trim().is_empty() {
        bail!("AI returned an empty brief for {}", lead.company);
    }
    if !markdown.contains('#') {
        tracing::warn!(
            company = %lead.company,
            preview = %truncate_chars(markdown.trim(), 120),
            "brief has no Markdown headings; writing it anyway for manual review"
        );
    }

    let written = storage::write_brief_atomic(data_dir, &slug, &markdown)
        .with_context(|| format!("Failed to write brief for {}", lead.company))?;
    lead.brief_path = storage::brief_relative_path(&slug);
    if lead.status == "go" || lead.status == "new" {
        lead.status = "drafted".into();
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::test_support::{test_stage_cfg, MockRunner};
    use crate::contacts::site_crawler::test_support::{fast_http, spawn_test_site};
    use std::fs;

    const BRIEF_MD: &str = "# Acme AI — Outreach Brief\n\n## 1. Company Snapshot\nAcme builds invoice agents.\n\n\
        ## 2. Contact Target\nJane Doe, CTO\n\n## 3. Dot-Connections\n- Their Rust ingestion ↔ My Rust CLI\n\n\
        ## 4. Hook Options\n1. Hook\n\n## 5. Cold Email (Starting Point)\n**Subject:** Hi\n\nBody.\n\n\
        ## 6. Follow-Up (send ~5-7 days later)\nFollow-up.";

    fn setup(profile: Option<&str>) -> (tempfile::TempDir, tempfile::TempDir) {
        let data = tempfile::tempdir().unwrap();
        if let Some(p) = profile {
            fs::write(data.path().join(storage::PROFILE_FILE), p).unwrap();
        }
        (data, tempfile::tempdir().unwrap())
    }

    fn lead() -> OutreachLead {
        OutreachLead {
            id: "l1".into(),
            company: "Acme AI, Inc.".into(),
            team_size: "14".into(),
            signal: "Raised $4M seed (2026-11-20)".into(),
            contact_name: "Jane Doe".into(),
            contact_title: "Co-founder & CTO".into(),
            status: "go".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn generates_brief_with_mock_runner_and_updates_lead() {
        let (data, cache) = setup(Some("# Candidate\nBuilt a Rust job-hunt CLI with axum."));
        let http = fast_http(cache.path());
        let runner = MockRunner::new([format!("```markdown\n{BRIEF_MD}\n```")]);
        let mut l = lead();

        let path = generate_brief(
            &http,
            &mut l,
            data.path(),
            &runner,
            &test_stage_cfg(),
            false,
        )
        .await
        .unwrap();

        assert_eq!(path, data.path().join("outreach/acme-ai-inc.md"));
        let written = fs::read_to_string(&path).unwrap();
        assert!(
            written.starts_with("# Acme AI — Outreach Brief"),
            "fence not stripped: {written}"
        );
        assert!(written.contains("## 6. Follow-Up"));
        assert!(!written.contains("```"));
        assert_eq!(l.brief_path, "outreach/acme-ai-inc.md");
        assert_eq!(l.status, "drafted");
        assert!(!data.path().join("outreach/acme-ai-inc.md.tmp").exists());

        assert_eq!(runner.call_count(), 1);
        let req = runner.request(0);
        assert_eq!(req.task_kind, TaskKind::Brief);
        assert!(req.json_schema.is_none());
        assert!(req.system_prompt.contains("## 3. Dot-Connections"));
        assert!(req
            .user_prompt
            .contains("Built a Rust job-hunt CLI with axum."));
        assert!(req.user_prompt.contains("Raised $4M seed"));
        assert!(req.user_prompt.contains("No website on file"));
    }

    #[tokio::test]
    async fn existing_brief_is_reused_unless_forced() {
        let (data, cache) = setup(Some("profile"));
        let http = fast_http(cache.path());
        storage::write_brief_atomic(data.path(), "acme-ai-inc", "# My edited brief\n").unwrap();
        let runner = MockRunner::new([BRIEF_MD]);
        let mut l = lead();

        let path = generate_brief(
            &http,
            &mut l,
            data.path(),
            &runner,
            &test_stage_cfg(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            runner.call_count(),
            0,
            "must not call AI for an existing brief"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "# My edited brief\n");
        assert_eq!(l.brief_path, "outreach/acme-ai-inc.md");
        assert_eq!(
            l.status, "go",
            "status untouched when nothing was generated"
        );

        generate_brief(&http, &mut l, data.path(), &runner, &test_stage_cfg(), true)
            .await
            .unwrap();
        assert_eq!(runner.call_count(), 1);
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("Company Snapshot"));
        assert_eq!(l.status, "drafted");
    }

    #[tokio::test]
    async fn yc_slug_names_the_file_and_sent_status_is_kept() {
        let (data, cache) = setup(Some("profile"));
        let http = fast_http(cache.path());
        let runner = MockRunner::new([BRIEF_MD]);
        let mut l = lead();
        l.yc_slug = "acme".into();
        l.status = "sent".into();
        let path = generate_brief(
            &http,
            &mut l,
            data.path(),
            &runner,
            &test_stage_cfg(),
            false,
        )
        .await
        .unwrap();
        assert!(path.ends_with("outreach/acme.md"));
        assert_eq!(l.brief_path, "outreach/acme.md");
        assert_eq!(l.status, "sent");
    }

    #[tokio::test]
    async fn missing_profile_is_a_helpful_error() {
        let (data, cache) = setup(None);
        let http = fast_http(cache.path());
        let runner = MockRunner::new([BRIEF_MD]);
        let mut l = lead();
        let err = generate_brief(
            &http,
            &mut l,
            data.path(),
            &runner,
            &test_stage_cfg(),
            false,
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("profile.md"), "{msg}");
        assert_eq!(runner.call_count(), 0);
        assert!(l.brief_path.is_empty());
    }

    #[tokio::test]
    async fn runner_failure_writes_nothing() {
        let (data, cache) = setup(Some("profile"));
        let http = fast_http(cache.path());
        let runner = MockRunner::new(Vec::<String>::new());
        let mut l = lead();
        assert!(generate_brief(
            &http,
            &mut l,
            data.path(),
            &runner,
            &test_stage_cfg(),
            false
        )
        .await
        .is_err());
        assert!(!data.path().join("outreach/acme-ai-inc.md").exists());
        assert_eq!(l.status, "go");
    }

    #[tokio::test]
    async fn brief_includes_crawled_website_context() {
        let site = spawn_test_site(vec![
            (
                "/",
                r#"<html><head><meta name="description" content="Acme turns invoices into payments with AI agents."></head>
                <body><a href="/team">Team</a><a href="https://github.com/acme-ai">GitHub</a>
                <p>Trusted by 200 finance teams.</p></body></html>"#
                    .to_string(),
            ),
            (
                "/team",
                "<html><body><h3>Jane Doe</h3><p>Co-founder &amp; CTO</p></body></html>".to_string(),
            ),
        ])
        .await;
        let (data, cache) = setup(Some("profile"));
        let http = fast_http(cache.path());
        let runner = MockRunner::new([BRIEF_MD]);
        let mut l = lead();
        l.website = site;
        generate_brief(
            &http,
            &mut l,
            data.path(),
            &runner,
            &test_stage_cfg(),
            false,
        )
        .await
        .unwrap();

        let user = runner.request(0).user_prompt;
        assert!(user.contains("Product summary (from website): Acme turns invoices into payments"));
        assert!(user.contains("Trusted by 200 finance teams."));
        assert!(user.contains("- Jane Doe — Co-founder & CTO"));
        assert!(user.contains("GitHub: https://github.com/acme-ai"));
    }

    #[test]
    fn clean_markdown_only_strips_whole_document_fences() {
        assert_eq!(clean_markdown("```md\n# A\n```"), "# A\n");
        assert_eq!(
            clean_markdown("# A\n```rust\nfn x(){}\n```"),
            "# A\n```rust\nfn x(){}\n```\n"
        );
        assert_eq!(
            clean_markdown("```python\nprint()\n```"),
            "```python\nprint()\n```\n"
        );
    }
}
