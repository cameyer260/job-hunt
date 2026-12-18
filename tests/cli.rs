//! Offline checks for errors that should be visible to shell scripts.
use job_hunt::models::OutreachLead;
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
    for args in [vec!["ats-resolve"], vec!["scan", "--sources", "github,ats"]] {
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
