//! Offline checks for errors that should be visible to shell scripts.
use job_hunt::models::{OutreachLead, Posting};
use job_hunt::pipeline::normalize::compute_lead_id;
use job_hunt::sources::targets::{save_targets, targets_path, TargetCompany};
use job_hunt::storage;
use std::process::Command;

fn cli(dir: &tempfile::TempDir) -> Command {
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "[paths]\ndata_dir='data'\ncache_dir='cache'\nstate_dir='state'\n",
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_job-hunt"));
    cmd.current_dir(dir.path()).arg("--config").arg(config);
    // Keyed APIs stay off however the developer's shell is set up: blank counts as unset, and
    // `.env` never overrides a variable that is present.
    for key in [
        "OPENROUTER_API_KEY",
        "USAJOBS_API_KEY",
        "USAJOBS_EMAIL",
        "JOOBLE_API_KEY",
        "THEIRSTACK_API_KEY",
    ] {
        cmd.env(key, "");
    }
    cmd
}

#[test]
fn unrecognized_sources_do_not_rewrite_data_or_publish_healthy_runs() {
    let dir = tempfile::tempdir().unwrap();
    for action in ["scan", "discover"] {
        let output = cli(&dir)
            .args([action, "--sources", "typo"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("sources selected"));
    }
    assert!(!dir.path().join("data").exists());
    assert!(!dir.path().join("state/logs/runs.jsonl").exists());
}

#[test]
fn missing_profile_is_a_failed_brief_command() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let lead = OutreachLead {
        company: "Test Company".into(),
        status: "go".into(),
        ..Default::default()
    };
    storage::write_outreach(&data, std::slice::from_ref(&lead)).unwrap();
    let output = cli(&dir).arg("brief").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("profile.md"));
    assert_eq!(storage::read_outreach(&data).unwrap(), vec![lead]);
}

#[test]
fn retired_commands_cannot_silently_skip_sources() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["ats-resolve"],
        vec!["scan", "--sources", "github,ats-resolve"],
    ] {
        assert!(!cli(&dir).args(args).output().unwrap().status.success());
    }
    assert!(!dir.path().join("data").exists());
}

#[test]
fn bulk_contact_and_draft_commands_ignore_non_go_leads() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let leads: Vec<_> = ["new", "skip", "drafted", "sent"]
        .into_iter()
        .map(|status| OutreachLead {
            company: status.to_string(),
            status: status.to_string(),
            ..Default::default()
        })
        .collect();
    storage::write_outreach(&data, &leads).unwrap();
    for command in ["enrich", "brief", "prepare"] {
        let output = cli(&dir).arg(command).output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("No 'go' leads"));
    }
    assert_eq!(storage::read_outreach(&data).unwrap(), leads);
    assert!(!data.join("outreach").exists());
}

fn outreach_only(name: &str, city: &str) -> TargetCompany {
    TargetCompany {
        name: name.into(),
        ats: String::new(),
        board: String::new(),
        website: String::new(),
        city: city.into(),
        company_type: "fortune_500_enterprise".into(),
        industry: "healthcare_biotech".into(),
        enabled: true,
    }
}

fn open_posting(company: &str, source: &str) -> Posting {
    Posting {
        id: format!("{company} {source}"),
        company: company.into(),
        title: "Software Engineer Intern".into(),
        role_tier: 1,
        role_track: "swe".into(),
        sources: source.into(),
        url: format!("https://jobs.example.test/{source}"),
        first_seen: "2026-12-01".into(),
        ..Default::default()
    }
}

fn by_company(leads: &[OutreachLead], company: &str) -> Option<OutreachLead> {
    leads.iter().find(|l| l.company == company).cloned()
}

#[test]
fn scan_routes_watchlist_targets_without_postings_into_company_outreach() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    save_targets(
        &data,
        &[
            outreach_only("Gateway Health", "St. Louis, MO"),
            outreach_only("Prairie Mutual", "Kansas City, MO"),
            outreach_only("Open Roles Inc", "Chicago, IL"),
        ],
    )
    .unwrap();
    let startup = OutreachLead {
        id: "startup".into(),
        company: "Tiny Robots".into(),
        status: "go".into(),
        contact_name: "Founder Person".into(),
        email: "founder@tinyrobots.test".into(),
        notes: "met at a meetup".into(),
        ..Default::default()
    };
    let contacted = OutreachLead {
        id: compute_lead_id("Prairie Mutual", ""),
        company: "Prairie Mutual".into(),
        status: "sent".into(),
        contact_name: "Engineering Manager".into(),
        email: "em@prairie.test".into(),
        brief_path: "outreach/prairie-mutual.md".into(),
        sent_date: "2026-12-02".into(),
        notes: "follow up in January".into(),
        signal_date: "2026-12-01".into(),
        source: "watchlist".into(),
        channel: "company".into(),
        ..Default::default()
    };
    storage::write_outreach(&data, &[startup.clone(), contacted.clone()]).unwrap();
    // An open posting from a source this scan does not run: it stays open, and its employer
    // needs no cold outreach.
    let listed = open_posting("Open Roles Inc", "simplify");
    storage::write_postings(&data, std::slice::from_ref(&listed)).unwrap();

    let output = cli(&dir)
        .args(["scan", "--sources", "targets", "--no-llm-dedupe"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "Watchlist: 2 employer(s) without open intern postings in outreach.csv (1 new)"
        ),
        "{stdout}"
    );

    let leads = storage::read_outreach(&data).unwrap();
    assert_eq!(leads.len(), 3);
    assert_eq!(by_company(&leads, "Tiny Robots"), Some(startup));
    assert!(by_company(&leads, "Open Roles Inc").is_none());

    let kept = by_company(&leads, "Prairie Mutual").unwrap();
    assert_eq!(
        (
            kept.status.as_str(),
            kept.contact_name.as_str(),
            kept.email.as_str()
        ),
        ("sent", "Engineering Manager", "em@prairie.test")
    );
    assert_eq!(
        (
            kept.brief_path.as_str(),
            kept.sent_date.as_str(),
            kept.notes.as_str()
        ),
        (
            "outreach/prairie-mutual.md",
            "2026-12-02",
            "follow up in January"
        )
    );
    assert!(kept.is_company_channel());

    let added = by_company(&leads, "Gateway Health").unwrap();
    assert!(added.is_company_channel());
    assert_eq!(
        (
            added.source.as_str(),
            added.status.as_str(),
            added.location_rank
        ),
        ("watchlist", "new", 3)
    );
    assert!(added
        .signal
        .starts_with("Target watchlist (healthcare / biotech)"));

    let postings = storage::read_postings(&data).unwrap();
    assert_eq!(postings.len(), 1);
    assert_eq!(postings[0].status, "new");
    // Watchlist entries tag their company's postings.
    assert_eq!(
        (
            postings[0].company_type.as_str(),
            postings[0].industry.as_str()
        ),
        ("fortune_500_enterprise", "healthcare_biotech")
    );
}

#[test]
fn keyed_regional_searches_skip_without_keys_and_close_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let regional: Vec<Posting> = ["usajobs", "jooble", "theirstack", "builtin"]
        .into_iter()
        .map(|source| open_posting(&format!("{source} employer"), source))
        .collect();
    storage::write_postings(&data, &regional).unwrap();

    let output = cli(&dir)
        .args([
            "scan",
            "--sources",
            "usajobs,jooble,theirstack",
            "--no-llm-dedupe",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let postings = storage::read_postings(&data).unwrap();
    assert_eq!(postings.len(), 4);
    assert!(postings.iter().all(|p| p.status == "new"), "{postings:?}");
    // Not running `targets` reads the watchlist only for tags and never seeds it.
    assert!(!targets_path(&data).exists());

    let log = std::fs::read_to_string(dir.path().join("state/logs/runs.jsonl")).unwrap();
    for var in [
        "USAJOBS_API_KEY",
        "USAJOBS_EMAIL",
        "JOOBLE_API_KEY",
        "THEIRSTACK_API_KEY",
    ] {
        assert!(log.contains(var), "{var}: {log}");
    }
}

#[test]
fn discover_routes_only_outreach_only_targets_and_keeps_company_leads() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let board = TargetCompany {
        ats: "greenhouse".into(),
        board: "boardco".into(),
        ..outreach_only("Board Co", "Chicago, IL")
    };
    save_targets(
        &data,
        &[outreach_only("Gateway Health", "St. Louis, MO"), board],
    )
    .unwrap();
    let manual = OutreachLead {
        id: "manual".into(),
        company: "Manual Employer".into(),
        status: "drafted".into(),
        channel: "company".into(),
        brief_path: "outreach/manual-employer.md".into(),
        ..Default::default()
    };
    storage::write_outreach(&data, std::slice::from_ref(&manual)).unwrap();

    let output = cli(&dir)
        .args(["discover", "--sources", "targets", "--no-llm"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let leads = storage::read_outreach(&data).unwrap();
    assert_eq!(leads.len(), 2, "{leads:?}");
    assert_eq!(by_company(&leads, "Manual Employer"), Some(manual));
    assert!(by_company(&leads, "Board Co").is_none());
    let routed = by_company(&leads, "Gateway Health").unwrap();
    assert!(routed.is_company_channel());
    assert_eq!(routed.source, "watchlist");
}

fn ai(dir: &tempfile::TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_job-hunt"));
    cmd.current_dir(dir.path()).arg("ai").args(args);
    cmd
}

#[test]
fn preview_and_save_keep_other_settings_and_comments() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    let original = "# my settings\n[paths]\ndata_dir='private'\n[ai.extract]\nharness='claude' # keep this note\nmodel='alpha'\n[ai.brief]\nharness='claude'\n";
    std::fs::write(&file, original).unwrap();
    let preview = ai(&dir, &["--ai", "codex", "--stage", "extract"])
        .output()
        .unwrap();
    assert!(preview.status.success());
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(text.contains("harness=codex"));
    assert!(!text.contains("alpha"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    let save = ai(
        &dir,
        &[
            "--stage", "extract", "--ai", "codex", "--effort", "high", "--save",
        ],
    )
    .output()
    .unwrap();
    assert!(save.status.success(), "{:?}", save);
    let updated = std::fs::read_to_string(&file).unwrap();
    assert!(updated.starts_with("# my settings\n[paths]\ndata_dir='private'"));
    assert!(updated.contains("# keep this note"));
    assert!(updated.ends_with("[ai.brief]\nharness='claude'\n"));
    let cfg = job_hunt::config::Config::load(Some(&file)).unwrap();
    assert_eq!(cfg.ai.extract.harness, "codex");
    assert_eq!(cfg.ai.extract.model, "");
    assert_eq!(cfg.ai.extract.effort, "high");
    assert_eq!(cfg.ai.brief.effort, "high");
    assert!(!dir.path().join("private").exists());
}

#[test]
fn save_is_all_or_nothing_even_when_a_check_fails() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    let original = "[ai.brief]\nharness='pi'\n";
    std::fs::write(&file, original).unwrap();
    for args in [
        vec!["--save"],
        vec!["--ai", "other", "--save"],
        vec!["--ai", "cursor", "--effort", "high", "--save"],
        vec!["--ai", "codex", "--effort", "xx", "--save"],
        vec!["--check", "--save", "--ai", "grok"],
    ] {
        let res = ai(&dir, &args).env("PATH", dir.path()).output().unwrap();
        assert!(!res.status.success());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }
    let cfg = job_hunt::config::Config::load(Some(&file)).unwrap();
    assert!(cfg.ai.brief.model.is_empty() && cfg.ai.brief.effort.is_empty());
}

#[test]
fn defaults_can_be_saved_in_an_empty_config_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), "").unwrap();
    let save = ai(
        &dir,
        &[
            "--ai", "grok", "--model", "stub", "--effort", "high", "--save",
        ],
    )
    .output()
    .unwrap();
    assert!(save.status.success(), "{save:?}");
    let output = ai(&dir, &[]).output().unwrap();
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .matches("harness=grok  model=stub  effort=high")
            .count(),
        2
    );
}

#[cfg(unix)]
fn fake_harness(dir: &tempfile::TempDir, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.path().join(name);
    std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn prepare_uses_overrides_only_for_go_and_preserves_prior_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut lead = OutreachLead {
        company: "Synthetic Company".into(),
        id: "yes".into(),
        status: "go".into(),
        contact_name: "Person".into(),
        email: "person@example.test".into(),
        linkedin: "present".into(),
        ..Default::default()
    };
    let untouched = OutreachLead {
        company: "Leave Alone".into(),
        id: "no".into(),
        ..Default::default()
    };
    storage::write_outreach(&data, &[lead.clone(), untouched.clone()]).unwrap();
    std::fs::write(data.join("profile.md"), "Dummy profile").unwrap();
    fake_harness(
        &dir,
        "codex",
        r##"
[ "$1" = exec ]
case "$*" in *"--model fake-model"*) ;; *) exit 2 ;; esac
case "$*" in *'model_reasoning_effort="high"'*) ;; *) exit 3 ;; esac
input=$(/bin/cat)
case "$input" in *"Dummy profile"*) ;; *) exit 4 ;; esac
echo "# Sample brief"
"##,
    );
    let res = cli(&dir)
        .args([
            "prepare",
            "--ai",
            "codex",
            "--model",
            "fake-model",
            "--effort",
            "high",
        ])
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(res.status.success(), "{res:?}");
    lead.status = "drafted".into();
    lead.brief_path = "outreach/synthetic-company.md".into();
    assert_eq!(
        storage::read_outreach(&data).unwrap(),
        vec![lead.clone(), untouched]
    );
    let path = data.join(lead.brief_path);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "---\nstatus: draft\n---\n\n# Sample brief\n"
    );
    std::fs::write(&path, "Edited").unwrap();
    let repeat = cli(&dir)
        .arg("prepare")
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(repeat.status.success());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "Edited");
}

#[cfg(unix)]
#[test]
fn prepare_drafts_company_channel_leads_with_the_company_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut lead = OutreachLead {
        company: "Gateway Health".into(),
        id: compute_lead_id("Gateway Health", ""),
        status: "go".into(),
        contact_name: "Engineering Manager".into(),
        email: "em@gateway.test".into(),
        linkedin: "present".into(),
        source: "watchlist".into(),
        channel: "company".into(),
        ..Default::default()
    };
    storage::write_outreach(&data, std::slice::from_ref(&lead)).unwrap();
    std::fs::write(data.join("profile.md"), "Dummy profile").unwrap();
    fake_harness(
        &dir,
        "codex",
        r##"
input="$* $(/bin/cat)"
case "$input" in *"established company (not a startup)"*) ;; *) exit 5 ;; esac
case "$input" in *"Dummy profile"*) ;; *) exit 4 ;; esac
echo "# Company brief"
"##,
    );
    let res = cli(&dir)
        .args(["prepare", "--ai", "codex"])
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(res.status.success(), "{res:?}");
    lead.status = "drafted".into();
    lead.brief_path = "outreach/gateway-health.md".into();
    assert_eq!(storage::read_outreach(&data).unwrap(), vec![lead.clone()]);
    assert!(std::fs::read_to_string(data.join(lead.brief_path))
        .unwrap()
        .contains("# Company brief"));
}

#[cfg(unix)]
#[test]
fn each_adapter_supports_synthetic_json_and_plain_text_checks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), "").unwrap();
    for (choice, executable) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("agy", "agy"),
        ("grok", "grok"),
        ("pi", "pi"),
        ("cursor", "cursor-agent"),
    ] {
        fake_harness(
            &dir,
            executable,
            r#"
input="$* $(/bin/cat)"
case "$input" in
  *"JOB_HUNT_OK"*) echo JOB_HUNT_OK ;;
  *'{"ok":true}'*) echo '{"ok":true}' ;;
  *) exit 3 ;;
esac
"#,
        );
        let res = ai(
            &dir,
            &[
                "--ai", choice, "--model", "dummy", "--effort", "high", "--check",
            ],
        )
        .env("PATH", dir.path())
        .output()
        .unwrap();
        assert!(res.status.success(), "{choice}: {res:?}");
        assert_eq!(
            String::from_utf8(res.stdout)
                .unwrap()
                .matches("check passed")
                .count(),
            2
        );
    }
}
