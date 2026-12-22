//! End-to-end subprocess test for `job-hunt native-host` Chrome Native Messaging protocol.

use job_hunt::autofill::native_host::read_frame;
use job_hunt::storage;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

fn send_native(bin: &str, config: &std::path::Path, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(bin)
        .args(["--config", &config.display().to_string(), "native-host"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn job-hunt native-host");

    {
        let mut stdin = child.stdin.take().unwrap();
        for req in requests {
            let bytes = serde_json::to_vec(req).unwrap();
            stdin.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
            stdin.write_all(&bytes).unwrap();
        }
        stdin.flush().unwrap();
        // Drop stdin -> EOF -> native-host MUST exit promptly without hanging
    }

    let output = child.wait_with_output().expect("wait native-host");
    assert!(
        output.status.success(),
        "native-host failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut cursor = std::io::Cursor::new(output.stdout);
    let mut responses = Vec::new();
    while let Some(raw) = read_frame(&mut cursor).unwrap() {
        responses.push(serde_json::from_slice::<Value>(&raw).unwrap());
    }
    responses
}

#[test]
fn native_host_handles_full_lifecycle_and_exits_on_eof() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let state = dir.path().join("state");
    let resumes = dir.path().join("resumes");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&resumes).unwrap();
    let pdf = resumes.join("resume-v5.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n%stub test resume\n").unwrap();
    std::fs::write(
        data.join("profile.md"),
        "- **Name:** Alex Rivera\n- **Email:** alex@example.test\n",
    )
    .unwrap();

    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[paths]\ndata_dir = {:?}\nstate_dir = {:?}\n",
            data.display().to_string(),
            state.display().to_string()
        ),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_job-hunt");

    // 1. Initialize autofill.json via CLI
    let init = Command::new(bin)
        .args([
            "--config",
            &config.display().to_string(),
            "autofill",
            "init",
            "--resume-dir",
            &resumes.display().to_string(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{:?}", init);

    // 2. Run multiple native-host messages in a single invocation
    let responses = send_native(
        bin,
        &config,
        &[
            json!({"id": "1", "action": "ping", "payload": {}}),
            json!({"id": "2", "action": "get_profile", "payload": {}}),
            json!({"id": "3", "action": "get_resume", "payload": {}}),
            json!({"id": "4", "action": "save_answer", "payload": {"question": "Are you 18+?", "answer": "Yes", "ats": "Greenhouse"}}),
            json!({"id": "5", "action": "log_application", "payload": {"company": "TestCorp", "role": "SWE Intern", "job_url": "https://boards.greenhouse.io/testcorp/jobs/42", "ats": "Greenhouse"}}),
            json!({"id": "6", "action": "lookup_job", "payload": {"url": "https://boards.greenhouse.io/testcorp/jobs/42"}}),
            json!({"id": "7", "action": "save_trace_log", "payload": {"ats": "Greenhouse", "company": "TestCorp", "summary": {"filled": 10, "failed": 0}}}),
            json!({"id": "8", "action": "save_bug_report", "payload": {"ats": "Workday", "company": "TestCorp", "sanitized_html": "<form></form>"}}),
            json!({"id": "9", "action": "list_logs", "payload": {"limit": 10}}),
        ],
    );

    assert_eq!(responses.len(), 9);
    for r in &responses {
        assert_eq!(r["ok"], true, "failed response: {r}");
    }
    assert_eq!(responses[0]["data"]["has_profile"], true);
    assert_eq!(responses[1]["data"]["profile"]["personal"]["first_name"], "Alex");
    assert_eq!(responses[2]["data"]["filename"], "resume-v5.pdf");
    assert!(!responses[2]["data"]["data_base64"].as_str().unwrap().is_empty());
    assert_eq!(responses[3]["data"]["key"], "are you 18");
    assert_eq!(responses[4]["data"]["action"], "created");
    assert_eq!(responses[5]["data"]["already_applied"], true);
    assert_eq!(responses[8]["data"]["entries"].as_array().unwrap().len(), 2);

    let apps = storage::read_applications(&data).unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].company, "TestCorp");
}
