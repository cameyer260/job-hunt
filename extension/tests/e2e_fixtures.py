#!/usr/bin/env python3
"""
Tier 1 Playwright E2E test suite for the Job Hunt Autofill Chrome MV3 extension.
Loads the REAL unpacked extension in Chromium + pipes requests to the REAL compiled
`job-hunt native-host` Rust binary on a temporary data_dir with a stubbed AI CLI.

Run:
  uv run --no-project --with playwright python3 extension/tests/e2e_fixtures.py
"""

from __future__ import annotations

import http.server
import json
import os
import shutil
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from playwright.sync_api import sync_playwright

REPO_ROOT = Path(__file__).resolve().parents[2]
EXTENSION_DIR = REPO_ROOT / "extension"
FIXTURES_DIR = Path(__file__).resolve().parent / "fixtures"
EXPECTED_EXT_ID = "ababbdfkdogacjjdojdlkabcdfgfgojd"


def find_job_hunt_bin() -> Path:
    for cand in (
        REPO_ROOT / "target" / "debug" / "job-hunt",
        REPO_ROOT / "target" / "release" / "job-hunt",
    ):
        if cand.is_file():
            return cand
    raise RuntimeError("job-hunt binary not found; run `cargo build` first")


def call_native_host(bin_path: Path, config_path: Path, env: dict[str, str], msg: dict) -> dict:
    raw = json.dumps(msg).encode("utf-8")
    frame = struct.pack("<I", len(raw)) + raw
    proc = subprocess.run(
        [str(bin_path), "--config", str(config_path), "native-host"],
        input=frame,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        timeout=20,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"native-host exit {proc.returncode}: {proc.stderr.decode(errors='replace')}")
    if len(proc.stdout) < 4:
        raise RuntimeError("native-host produced empty stdout")
    resp_len = struct.unpack("<I", proc.stdout[:4])[0]
    return json.loads(proc.stdout[4 : 4 + resp_len].decode("utf-8"))


def start_servers(bin_path: Path, config_path: Path, env: dict[str, str]):
    class FixtureHandler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(FIXTURES_DIR), **kwargs)

        def log_message(self, *_args):
            pass

    class BridgeHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length)
            msg = json.loads(body.decode("utf-8"))
            resp = call_native_host(bin_path, config_path, env, msg)
            out = json.dumps(resp).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        def log_message(self, *_args):
            pass

    fixture_srv = socketserver.TCPServer(("127.0.0.1", 0), FixtureHandler)
    bridge_srv = socketserver.TCPServer(("127.0.0.1", 0), BridgeHandler)
    threading.Thread(target=fixture_srv.serve_forever, daemon=True).start()
    threading.Thread(target=bridge_srv.serve_forever, daemon=True).start()
    return fixture_srv, bridge_srv


def setup_temp_env(tmp: Path):
    data_dir = tmp / "data"
    state_dir = tmp / "state"
    resumes_dir = tmp / "resumes"
    fake_bin = tmp / "bin"
    for d in (data_dir, state_dir, resumes_dir, fake_bin, resumes_dir / "forward-deployed-engineer"):
        d.mkdir(parents=True, exist_ok=True)

    # Create stub PDFs
    generic_pdf = resumes_dir / "resume-v5.pdf"
    fde_pdf = resumes_dir / "forward-deployed-engineer" / "Alex_Rivera_FDE.pdf"
    generic_pdf.write_bytes(b"%PDF-1.4\n%Generic SWE Resume\n")
    fde_pdf.write_bytes(b"%PDF-1.4\n%Forward Deployed Engineer Resume\n")

    # Fake `pi` CLI that responds deterministically for single, batch drafts, and unknown-field fallback
    fake_pi = fake_bin / "pi"
    fake_pi.write_text(
        """#!/bin/sh
args="$*"
case "$args" in
  *"UNRESOLVED FORM FIELDS"*)
    python3 -c '
import sys, re, json
text = " ".join(sys.argv[1:])
m = re.search(r"=== UNRESOLVED FORM FIELDS ===\\s*(\\[.*\\])", text, re.S)
ans = {}
if m:
    try:
        items = json.loads(m.group(1))
        for it in items:
            lbl = (it.get("label") or "").lower()
            fid = it.get("id")
            if "night" in lbl or "shift" in lbl or "agile" in lbl:
                ans[fid] = None
            elif "remote" in lbl or "hybrid" in lbl:
                ans[fid] = "Yes"
            else:
                ans[fid] = None
    except Exception:
        pass
print(json.dumps({"answers": ans}))
' "$@"
    ;;
  *"QUESTIONS TO ANSWER"*)
    python3 -c '
import sys, re, json
text = " ".join(sys.argv[1:])
ids = re.findall(r"\\"id\\":\\s*\\"([^\\"]+)\\"", text)
ans = {i: f"Grounded AI batch draft for {i} referencing ExampleTech and DemoApp." for i in ids}
print(json.dumps({"answers": ans}))
' "$@"
    ;;
  *"Rewrite the existing draft to be noticeably shorter"*)
    echo "Built DemoApp and ExampleTech services end-to-end; excited for Acme AI."
    ;;
  *)
    echo "At ExampleTech I shipped 50+ TypeScript features and extended an autonomous coding agent, which matches this role."
    ;;
esac
""",
        encoding="utf-8",
    )
    fake_pi.chmod(0o755)

    (data_dir / "profile.md").write_text(
        "# Candidate Profile — Alex Rivera\n"
        "- **Name:** Alex Rivera\n"
        "- **Email:** alex.rivera@example.test\n",
        encoding="utf-8",
    )

    autofill_profile = {
        "personal": {
            "first_name": "Alex",
            "last_name": "Rivera",
            "preferred_name": "Alex",
            "full_name": "Alex Rivera",
            "email": "alex.rivera@example.test",
            "phone": "555-234-5678",
            "phone_device_type": "Mobile",
            "address_line1": "123 Test Oak Ave",
            "address_line2": "",
            "city": "Springfield",
            "county": "Sangamon County",
            "state": "Illinois",
            "state_abbr": "IL",
            "postal_code": "62701",
            "country": "United States",
            "linkedin": "https://www.linkedin.com/in/alexrivera-test",
            "github": "https://github.com/alexrivera-test",
            "portfolio": "https://alexrivera.test",
            "x_url": "https://x.com/alexrivera_test",
        },
        "work_authorization": {
            "us_authorized": True,
            "requires_sponsorship": False,
            "us_citizen": True,
            "over_18": True,
            "citizenship_status": "US Citizen",
        },
        "education": [
            {
                "school": "State University Springfield",
                "degree": "Bachelor of Science",
                "degree_level": "Bachelor's",
                "field_of_study": "Computer Science",
                "minor": "Mathematics",
                "gpa": "3.57",
                "start_month": 8,
                "start_year": 2024,
                "end_month": 12,
                "end_year": 2027,
                "currently_attending": True,
            }
        ],
        "experience": [
            {
                "title": "Software Engineer Intern",
                "company": "ExampleTech",
                "location": "Remote",
                "start_month": 3,
                "start_year": 2026,
                "end_month": 8,
                "end_year": 2026,
                "currently_working": False,
                "description": "Shipped 50+ full-stack TypeScript features.",
            }
        ],
        "eeo": {
            "hispanic_or_latino": "Yes",
            "race": "Hispanic or Latino",
            "race_fallback": "White",
            "gender": "Male",
            "sexual_orientation": "Heterosexual",
            "transgender": "No",
            "veteran_status": "I am not a protected veteran",
            "disability_status": "No, I do not have a disability",
        },
        "defaults": {
            "how_did_you_hear": "Job Board",
            "willing_to_relocate": "Yes",
            "previously_worked_here": "No",
            "related_to_employee": "No",
            "consent_sms": "No",
            "target_season": "Summer 2027",
            "earliest_start_date": "2027-05-15",
            "desired_salary": "$90,000",
        },
        "skills": [
            "TypeScript", "Python", "Dart", "Rust", "Java", "C++", "SQL",
            "React", "Next.js", "Node.js", "Flutter", "Git", "Docker", "Postgres"
        ],
        "resumes": {
            "default": "generic-swe",
            "variants": [
                {
                    "id": "generic-swe",
                    "label": "Generic SWE (resume-v5.pdf)",
                    "path": str(generic_pdf),
                    "keywords": ["software", "backend"],
                },
                {
                    "id": "forward-deployed-engineer",
                    "label": "Forward Deployed Engineer",
                    "path": str(fde_pdf),
                    "keywords": ["forward deployed", "fde", "customer"],
                },
            ],
        },
    }
    (data_dir / "autofill.json").write_text(json.dumps(autofill_profile, indent=2), encoding="utf-8")

    # Pre-seed one saved Answer Memory entry
    answers_mem = {
        "answers": {
            "are you available for full time 40 hours per week": {
                "question": "Are you available for full-time 40 hours per week?",
                "answer": "Yes",
                "ats": "Greenhouse",
                "updated_at": "2026-12-21T00:00:00Z",
                "use_count": 1,
            }
        }
    }
    (data_dir / "autofill_answers.json").write_text(json.dumps(answers_mem, indent=2), encoding="utf-8")

    # Pre-seed postings.csv with Acme AI row to verify Log Applied flips it to `applied`
    (data_dir / "postings.csv").write_text(
        "id,company,title,role_tier,role_track,locations,location_rank,remote,seasons,posted,updated,sources,url,ats,status,first_seen,notes\n"
        "p-acme,Acme AI,Software Engineer Intern (Summer 2027),1,swe,Remote,1,true,Summer 2027,2026-12-15,2026-12-15,simplify,http://127.0.0.1/greenhouse.html,greenhouse,new,2026-12-15,\n",
        encoding="utf-8",
    )

    config_path = tmp / "config.toml"
    config_path.write_text(
        f"[paths]\ndata_dir = {json.dumps(str(data_dir))}\nstate_dir = {json.dumps(str(state_dir))}\n"
        f"[ai.autofill]\nharness = \"pi\"\nmodel = \"openrouter/openai/gpt-6-luna\"\neffort = \"low\"\n",
        encoding="utf-8",
    )

    env = os.environ.copy()
    env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
    return data_dir, state_dir, config_path, env


def click_overlay(page, btn_id: str):
    page.evaluate(
        """(id) => {
            const root = document.getElementById('jh-autofill-root');
            if (!root || !root.shadowRoot) throw new Error('Overlay missing');
            const btn = root.shadowRoot.getElementById(id);
            if (!btn) throw new Error('Overlay button missing: ' + id);
            btn.click();
        }""",
        btn_id,
    )


def get_overlay_status(page) -> str:
    return page.evaluate(
        """() => {
            const root = document.getElementById('jh-autofill-root');
            return root?.shadowRoot?.getElementById('statusBox')?.textContent || '';
        }"""
    )


def wait_overlay_ready(page):
    page.wait_for_function("() => !!document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('btnFill')", timeout=8000)


def main():
    bin_path = find_job_hunt_bin()
    tmp = Path(tempfile.mkdtemp(prefix="jh-ext-e2e-"))
    fixture_srv = bridge_srv = None
    try:
        data_dir, state_dir, config_path, env = setup_temp_env(tmp)
        fixture_srv, bridge_srv = start_servers(bin_path, config_path, env)
        fixture_base = f"http://127.0.0.1:{fixture_srv.server_address[1]}"
        bridge_url = f"http://127.0.0.1:{bridge_srv.server_address[1]}/"
        user_data = tmp / "chrome-profile"

        chromium_bin = shutil.which("chromium") or shutil.which("google-chrome-stable")
        assert chromium_bin, "chromium binary not found"

        with sync_playwright() as p:
            ctx = p.chromium.launch_persistent_context(
                str(user_data),
                executable_path=chromium_bin,
                headless=False,
                args=[
                    "--headless=new",
                    f"--disable-extensions-except={EXTENSION_DIR}",
                    f"--load-extension={EXTENSION_DIR}",
                    "--no-sandbox",
                ],
            )
            try:
                # 1. Verify extension loaded with deterministic ID & set test bridge URL
                sw = ctx.service_workers[0] if ctx.service_workers else ctx.wait_for_event("serviceworker", timeout=10000)
                ext_id = sw.url.split("/")[2]
                assert ext_id == EXPECTED_EXT_ID, f"Expected ext ID {EXPECTED_EXT_ID}, got {ext_id}"
                sw.evaluate("(u) => chrome.storage.local.set({ jhTestBridgeUrl: u })", bridge_url)
                print(f"[PASS] Extension loaded with deterministic ID: {ext_id}")

                page = ctx.new_page()
                # Hard safety block on any submit request
                page.route("**/*", lambda route: route.abort() if route.request.method in ("POST", "PUT", "PATCH") and "127.0.0.1" not in route.request.url else route.continue_())

                # ── TEST 1: Greenhouse fixture ──
                page.goto(f"{fixture_base}/greenhouse.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.4)
                click_overlay(page, "btnFill")
                page.wait_for_function("() => document.getElementById('first_name').value === 'Alex'", timeout=6000)
                time.sleep(0.5)

                assert page.input_value("#first_name") == "Alex"
                assert page.input_value("#last_name") == "Rivera"
                assert page.input_value("#email") == "alex.rivera@example.test"
                assert page.input_value("#phone") == "555-234-5678"
                assert page.input_value("#linkedin_url") == "https://www.linkedin.com/in/alexrivera-test"
                assert page.input_value("#github_url") == "https://github.com/alexrivera-test"
                assert page.input_value("#portfolio_url") == "https://alexrivera.test"
                # Qualifier traps MUST remain untouched!
                assert page.input_value("#phone_ext") == "", "Phone Extension trap was wrongly filled!"
                assert page.input_value("#emerg_name") == "", "Emergency Contact trap was wrongly filled!"
                assert page.input_value("#referred_by") == "", "Referral employee full name trap was wrongly filled!"
                assert page.input_value("#company_site") == "", "Company Website trap was wrongly filled!"
                # Resume PDF attached ONLY to real resume input, NOT parse input!
                parse_count = page.eval_on_selector("#parse_resume", "el => el.files.length")
                resume_name = page.eval_on_selector("#resume_file", "el => el.files[0]?.name || ''")
                assert parse_count == 0, "Parse resume dropzone should NOT be auto-attached!"
                assert resume_name == "resume-v5.pdf", f"Expected resume-v5.pdf, got {resume_name!r}"
                # React-Select combobox + native selects + EEO Hispanic->White fallback + Answer Memory
                assert page.text_content("#auth_display").strip() == "Yes"
                assert page.input_value("#sponsor_sel") == "no"
                assert page.input_value("#eeo_hisp") == "yes"
                assert page.input_value("#eeo_race") == "white", f"Expected White fallback, got {page.input_value('#eeo_race')}"
                assert page.input_value("#eeo_gender") == "male"
                assert page.input_value("#custom_shift") == "yes", "Answer Memory did not fill custom_shift!"
                print("[PASS] Greenhouse: fields, qualifier traps, React-Select, EEO Hispanic+White fallback, PDF upload, Answer Memory")

                # Test inline ✦ Draft button + ↓ Shorter on q_why, then top-right ✦ Draft All Open Questions for q_project
                inline_bars = page.locator('[data-jh-draft-bar]')
                assert inline_bars.count() == 2, f"Expected 2 inline draft bars, found {inline_bars.count()}"
                inline_bars.nth(0).locator("button", has_text="✦ Draft").click()
                page.wait_for_function("() => document.getElementById('q_why').value.includes('ExampleTech')", timeout=8000)
                inline_bars.nth(0).locator("button", has_text="↓ Shorter").click()
                page.wait_for_function("() => document.getElementById('q_why').value.includes('excited for Acme AI')", timeout=8000)
                # Top-right Draft All should fill the remaining empty open question (q_project)
                click_overlay(page, "btnDraftAll")
                page.wait_for_function("() => document.getElementById('q_project').value.includes('Grounded AI batch draft')", timeout=8000)
                print("[PASS] Inline ✦ Draft, ↓ Shorter, and top-right ✦ Draft All Open Questions")

                # Test Log Applied + Capture Bug
                click_overlay(page, "btnLog")
                time.sleep(0.6)
                apps_csv = (data_dir / "applications.csv").read_text(encoding="utf-8")
                postings_csv = (data_dir / "postings.csv").read_text(encoding="utf-8")
                assert "Acme AI" in apps_csv, f"applications.csv missing Acme AI: {apps_csv}"
                assert ",applied," in postings_csv, f"postings.csv not flipped to applied: {postings_csv}"

                click_overlay(page, "btnBug")
                time.sleep(0.6)
                bug_htmls = list((state_dir / "autofill-logs" / "bugs").glob("*.html"))
                assert len(bug_htmls) >= 1, "Capture Bug did not write sanitized HTML"
                bug_html_text = bug_htmls[0].read_text(encoding="utf-8")
                assert "alex.rivera@example.test" not in bug_html_text, "PII email leaked into bug snapshot!"
                traces = list((state_dir / "autofill-logs").glob("*.json"))
                assert len(traces) >= 1, "Routine trace log not saved"
                print("[PASS] Log Applied (CSV + posting flip), Capture Bug (redacted HTML), and trace logging")

                # ── TEST 2: Ashby fixture (Yes/No button groups + FDE multi-resume auto-match!) ──
                page.goto(f"{fixture_base}/ashby.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.4)
                selected_resume = page.evaluate(
                    "() => document.getElementById('jh-autofill-root').shadowRoot.getElementById('resumeSelect').value"
                )
                assert selected_resume == "forward-deployed-engineer", f"Expected auto-matched FDE resume, got {selected_resume}"
                click_overlay(page, "btnFill")
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                    timeout=10000,
                )
                time.sleep(0.3)
                assert page.input_value("#a_name") == "Alex Rivera"
                assert page.get_attribute('#yn_auth button[data-option="yes"]', "aria-pressed") == "true"
                assert page.get_attribute('#yn_sponsor button[data-option="no"]', "aria-pressed") == "true"
                assert page.is_checked("#a_gpa_35"), "GPA bucket radio did not match 3.57 -> '3.5 - 3.9'!"
                assert page.input_value("#a_gpa_num") == "3.57", f"Numeric GPA input got wrong value: {page.input_value('#a_gpa_num')!r}"
                assert page.is_checked("#a_deg_bs"), "Currently pursuing degree should select Bachelor's degree!"
                assert page.is_checked("#a_comp_none") and not page.is_checked("#a_comp_bs"), (
                    "Already-completed degrees must check 'I have not yet completed a degree' for a currently-attending student!"
                )
                assert not page.is_checked("#a_off_sd") and not page.is_checked("#a_off_sea"), (
                    "Office relocation city selector should be left for user (not failed)!"
                )
                assert page.is_checked("#a_race_hisp"), "Short 4-char 'Race' radio group title failed to match Hispanic or Latino!"
                assert page.locator("[data-jh-draft-bar]").count() == 1, (
                    f"Only #a_why should get a Draft bar (not conditional 'If you selected...'), got {page.locator('[data-jh-draft-bar]').count()}"
                )
                assert "Failed 0" in get_overlay_status(page), f"Ashby should have 0 failures, got: {get_overlay_status(page)!r}"
                fde_attached = page.eval_on_selector("#a_resume", "el => el.files[0]?.name || ''")
                assert fde_attached == "Alex_Rivera_FDE.pdf", f"Expected FDE PDF, got {fde_attached!r}"
                print("[PASS] Ashby: Yes/No groups, GPA bucket+numeric, completed vs pursuing degree, 4-char Race title, office skip, FDE resume")

                # ── TEST 3: Lever fixture ──
                page.goto(f"{fixture_base}/lever.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.4)
                click_overlay(page, "btnFill")
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                    timeout=10000,
                )
                assert page.input_value('input[name="urls[GitHub]"]') == "https://github.com/alexrivera-test"
                assert page.is_checked('input[name="reloc"][value="Yes"]')
                assert page.input_value("#lev_start") == "05/2027", f"Expected MM/YYYY start date '05/2027', got {page.input_value('#lev_start')!r}"
                assert page.input_value("#lev_hs_year") != "2027", "High School graduation year wrongly filled with college grad year 2027!"
                assert page.input_value("#lev_uni") == "Other (School Not Listed)", f"Long university select failed: {page.input_value('#lev_uni')!r}"
                assert page.input_value("#lev_grad_year") == "2027", f"Long intended graduation year select failed: {page.input_value('#lev_grad_year')!r}"
                assert "Failed 0" in get_overlay_status(page), f"Lever should have 0 failures, got: {get_overlay_status(page)!r}"
                print("[PASS] Lever: canonical fields, URLs, radio, MM/YYYY start date, long university & grad year selects, PDF upload")

                # ── TEST 4: Workday fixture (STRICT controlled React inputs + repeating panels + searchable typeahead!) ──
                page.goto(f"{fixture_base}/workday.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.4)

                # Verify Workday Create Account modal does NOT trigger "Log as Applied" toast or Answer Memory
                page.evaluate("() => { document.getElementById('wd_auth_modal').style.display = 'block'; }")
                page.click("#wd_acct_consent")
                page.click("#wd_create_acct_btn")
                time.sleep(1.1)
                toast_shown_after_signup = page.evaluate(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('submitToast')?.classList.contains('show') || false"
                )
                mem_shown_after_signup = page.evaluate(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('saveMemBox')?.classList.contains('show') || false"
                )
                assert not toast_shown_after_signup, "Create Account wrongly triggered Log as Applied toast!"
                assert not mem_shown_after_signup, "Create Account consent checkbox wrongly triggered Answer Memory!"

                click_overlay(page, "btnFill")
                # Wait for fill + 300ms read-back verification to finish cleanly
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                    timeout=30000,
                )
                time.sleep(0.3)
                source_chip = page.text_content("#source_chips [data-automation-id='selectedItem']")
                assert source_chip and source_chip.strip() == "LinkedIn Website", (
                    f"How Did You Hear About Us? should wait for async results and pick 'LinkedIn Website' over 'LinkedIn Referral', got {source_chip!r}"
                )
                assert page.is_checked("#prev_no"), "Opacity-0 'previously worked for company' radio was not set to No!"
                assert not page.is_checked("#wd_pref_cb"), "'I have a preferred name' checkbox should stay unchecked!"
                assert page.input_value("#wd_fn") == "Alex", "Workday First Name reverted (MAIN-world React bridge failed!)"
                assert page.input_value("#wd_ln") == "Rivera"
                assert page.input_value("#wd_addr") == "123 Test Oak Ave"
                assert page.input_value("#wd_city") == "Springfield"
                assert page.input_value("#wd_zip") == "62701"
                assert page.input_value("#wd_phone") == "555-234-5678"
                assert page.text_content("#wd_state").strip() == "Illinois"
                assert page.text_content("#phoneNumber--phoneType").strip() == "Mobile", (
                    f"Phone Device Type should override default 'Landline' to 'Mobile', got {page.text_content('#phoneNumber--phoneType')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--priorNames").strip() == "No", (
                    f"Prior names dropdown should be 'No' (never full_name/Yes!), got {page.text_content('#primaryQuestionnaire--priorNames')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--over18").strip() == "Yes", (
                    f"Over 18 dropdown should be 'Yes', got {page.text_content('#primaryQuestionnaire--over18')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--abc123").strip() == "Yes", (
                    f"Workday primaryQuestionnaire with aria-label='Select One Required' was not matched! got {page.text_content('#primaryQuestionnaire--abc123')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--immSupport").strip() == "No", (
                    f"Immigration Support to maintain work authorization must be 'No' (not us_authorized='Yes'!), got {page.text_content('#primaryQuestionnaire--immSupport')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--authWithoutSponsor").strip() == "Yes", (
                    f"Authorized to work without sponsorship must be 'Yes', got {page.text_content('#primaryQuestionnaire--authWithoutSponsor')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--empEligibility").strip() == "U.S. Citizen", (
                    f"Employment eligibility dropdown must pick 'U.S. Citizen', got {page.text_content('#primaryQuestionnaire--empEligibility')!r}"
                )
                assert page.input_value("#primaryQuestionnaire--desiredStart-dateSectionMonth-input") == "05"
                assert page.input_value("#primaryQuestionnaire--desiredStart-dateSectionDay-input") == "15"
                assert page.input_value("#primaryQuestionnaire--desiredStart-dateSectionYear-input") == "2027"
                assert page.text_content("#primaryQuestionnaire--essential").strip() == "Yes"
                assert page.text_content("#primaryQuestionnaire--essentialLong").strip() == "Yes", (
                    f"Long essential functions question failed: {page.text_content('#primaryQuestionnaire--essentialLong')!r}"
                )
                assert page.text_content("#primaryQuestionnaire--berkshire").strip() == "No"
                assert page.text_content("#secondaryQuestionnaire--minGpa").strip() == "Yes", (
                    f"Min 3.0 GPA question should be 'Yes' for 3.57 GPA, got {page.text_content('#secondaryQuestionnaire--minGpa')!r}"
                )
                assert page.text_content("#secondaryQuestionnaire--hybridAi").strip() == "Yes", (
                    f"Pass 2 AI fallback did not resolve novel hybrid question! got {page.text_content('#secondaryQuestionnaire--hybridAi')!r}"
                )
                assert page.input_value("#secondaryQuestionnaire--gradDate-dateSectionMonth-input") == "12"
                assert page.input_value("#secondaryQuestionnaire--gradDate-dateSectionDay-input") == "15"
                assert page.input_value("#secondaryQuestionnaire--gradDate-dateSectionYear-input") == "2027"
                assert page.input_value("#primaryQuestionnaire--salary") == "$45/hr - $55/hr", (
                    f"Desired salary should extract JD range, got {page.input_value('#primaryQuestionnaire--salary')!r}"
                )
                assert page.input_value("#primaryQuestionnaire--honeypot") == "", "Honeypot textarea must remain blank!"
                assert page.text_content("#wd_hisp").strip() == "Yes"
                assert page.text_content("#wd_race").strip() == "White (Not Hispanic or Latino)", (
                    f"Expected White fallback (ignoring Not Hispanic options), got {page.text_content('#wd_race')!r}"
                )
                assert page.text_content("#wd_ethnicity_walmart").strip() == "Hispanic (United States of America)", (
                    f"Expected Hispanic (never Asian/No Hispanic Origin!), got {page.text_content('#wd_ethnicity_walmart')!r}"
                )
                assert page.text_content("#personalInfoUS--veteranStatus").strip() == "I AM NOT A VETERAN", (
                    f"4-option VEVRAA veteran dropdown must pick 'I AM NOT A VETERAN' (never 'I IDENTIFY AS A VETERAN, JUST NOT A PROTECTED VETERAN'!), got {page.text_content('#personalInfoUS--veteranStatus')!r}"
                )
                assert page.text_content("#wd_veteran_ofccp").strip() == "I am not a protected veteran", (
                    f"3-option OFCCP veteran dropdown should pick 'I am not a protected veteran', got {page.text_content('#wd_veteran_ofccp')!r}"
                )
                assert page.is_checked('[id="6a39cd4e-ethnicityMulti"]') and not page.is_checked('[id="6a39cd4d-ethnicityMulti"]'), (
                    "Workday ethnicityMulti checkbox group must fall back to White (Not Hispanic or Latino) via eeo.race!"
                )
                assert page.input_value("#selfIdentifiedDisabilityData--dateSignedOn-dateSectionYear-input") != "", (
                    "WD115 Self-Identify dateSignedOn was not filled with today's date!"
                )
                assert page.input_value('#workExperience-4--jobTitle') == "Software Engineer Intern"
                assert page.input_value('#workExperience-4--companyName') == "ExampleTech"
                assert page.input_value('#workExperience-4--location') == "Remote", (
                    f"Work Experience Location should be 'Remote' (not home address!), got {page.input_value('#workExperience-4--location')!r}"
                )
                assert page.input_value('#workExperience-4--startDate-dateSectionMonth-input') == "03"
                assert page.input_value('#workExperience-4--startDate-dateSectionYear-input') == "2026"
                assert (page.text_content('#start_date_err') or "").strip() == "", (
                    f"Workday segmented date validation tripped prematurely: {page.text_content('#start_date_err')!r}"
                )
                assert page.input_value('#workExperience-4--roleDescription') == "Shipped 50+ full-stack TypeScript features."
                # Role Description and conditional "If the above answer is Yes..." must NOT get inline ✦ Draft buttons
                wd_draft_bars = page.locator('[data-jh-draft-bar]').count()
                assert wd_draft_bars == 1, f"Expected 1 inline Draft bar on Workday (#wd_why only, NOT Role Description or conditional follow-ups), got {wd_draft_bars}"
                wd_status = get_overlay_status(page)
                assert "Failed 0" in wd_status, f"Workday should have 0 failures, got: {wd_status!r}"
                assert page.input_value('#education-1--schoolName') == "State University Springfield"
                assert page.text_content('#education-1--degree').strip() == "Bachelor's Degree"
                fos_chip = page.text_content('[data-automation-id="formField-fieldOfStudy"] [data-automation-id="selectedItem"]')
                assert fos_chip and fos_chip.strip() == "Computer Science", f"Field of Study multiselect failed: {fos_chip!r}"
                assert page.input_value('#education-1--gradeAverage') == "3.57"
                skill_chips = page.eval_on_selector_all('#skills_chips [data-automation-id="selectedItem"]', "els => els.map(e => e.textContent)")
                assert len(skill_chips) == 10, f"Expected max 10 skills, got {len(skill_chips)}: {skill_chips!r}"
                assert "Docker" in skill_chips and "PostgreSQL" in skill_chips, f"JD-matched Docker/PostgreSQL should be prioritized: {skill_chips!r}"
                for bad_skill in ("Dart Guns", "Python IDLE", "C NMR", "Java Frameworks", "U-SQL"):
                    assert bad_skill not in skill_chips, f"Garbage skill {bad_skill!r} was wrongly added: {skill_chips!r}"
                assert "Python (Programming Language)" in skill_chips, f"Expected Python (Programming Language): {skill_chips!r}"
                assert "C++ Programming" in skill_chips, f"Expected flexible C++ Programming match: {skill_chips!r}"
                assert "Structured Query Language (SQL)" in skill_chips, f"Expected SQL acronym-in-parens match: {skill_chips!r}"
                # Click "+ Next Skill" in overlay to pull the next top unused skill from autofill.json
                click_overlay(page, "btnNextSkill")
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Added skill:')",
                    timeout=5000,
                )
                assert page.locator('#skills_chips [data-automation-id="selectedItem"]').count() == 11
                wd_resume = page.eval_on_selector("#wd_resume", "el => el.files[0]?.name || ''")
                assert wd_resume == "resume-v5.pdf"
                assert page.input_value("#webAddress-1--url") == "https://alexrivera.test", (
                    f"Workday Websites section did not click Add and fill portfolio URL: {page.input_value('#webAddress-1--url')!r}"
                )
                assert page.locator('#website_panels input[name="url"]').count() == 1

                # Verify Answer Memory suppresses company-specific questions ("WorkdayCorp") but prompts for reusable ones
                page.select_option("#wd_company_specific", "no")
                time.sleep(0.2)
                mem_on_company_q = page.evaluate(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('saveMemBox')?.classList.contains('show') || false"
                )
                assert not mem_on_company_q, "Company-specific question wrongly triggered Answer Memory!"
                page.select_option("#wd_reusable_q", "yes")
                page.wait_for_function(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('saveMemBox')?.classList.contains('show') === true",
                    timeout=3000,
                )

                # Verify final Review step "Submit" DOES trigger Log as Applied toast (while earlier step Submit does not)
                page.evaluate("() => { document.getElementById('wd_submit_btn').style.display = 'inline-block'; }")
                page.click("#wd_submit_btn")
                time.sleep(1.1)
                toast_on_early_step = page.evaluate(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('submitToast')?.classList.contains('show') || false"
                )
                assert not toast_on_early_step, "Submit on My Information step should not trigger Log as Applied!"
                page.evaluate("() => { document.querySelector('[data-automation-id=\"progressBarActiveStep\"]').textContent = 'Review'; }")
                page.click("#wd_submit_btn")
                page.wait_for_function(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('submitToast')?.classList.contains('show') === true",
                    timeout=3000,
                )
                print("[PASS] Workday: auth-modal submit guard, async How Did You Hear (LinkedIn Website), opacity-0 radio, MAIN-world React commits, prompt dropdowns, repeating Work/Edu panels, dates, searchable School, EEO fallback, PDF upload")

                # ── TEST 5: iCIMS nested iframe fixture ──
                page.goto(f"{fixture_base}/icims_host.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.4)
                click_overlay(page, "btnFill")
                frame = page.frame_locator("#icims_content_iframe")
                frame.locator("#ic_fn").wait_for(timeout=5000)
                time.sleep(1.0)
                assert frame.locator("#ic_fn").input_value() == "Alex", "iCIMS iframe First Name not filled!"
                assert frame.locator("#ic_ln").input_value() == "Rivera"
                assert frame.locator("#ic_em").input_value() == "alex.rivera@example.test"
                print("[PASS] iCIMS: cross-frame iframe relay autofill")

                # ── TEST 5b: Gem fixture (CSS-in-JS sibling span labels, nameless radio & checkbox groups, hidden file inputs) ──
                page.goto(f"{fixture_base}/gem.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.4)
                click_overlay(page, "btnFill")
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                    timeout=10000,
                )
                time.sleep(0.3)
                assert page.input_value("#gem_fn") == "Alex"
                assert page.input_value("#gem_ln") == "Rivera"
                assert page.input_value("#gem_em") == "alex.rivera@example.test"
                assert page.input_value("#gem_city") == "Springfield"
                assert page.input_value("#gem_state") == "Illinois"
                assert page.input_value("#gem_country") == "United States"
                assert page.input_value("#gem_ref") == "", "Referral trap field was wrongly filled!"
                assert page.input_value("#gem_gh") == "https://github.com/alexrivera-test"
                assert page.input_value("#gem_major") == "Computer Science"
                assert page.input_value("#gem_grad") == "December 2027"
                assert page.is_checked("#gem_hear_li")
                assert page.is_checked("#gem_auth_yes")
                assert page.is_checked("#gem_spons_no")
                assert page.is_checked("#gem_g_m") and not page.is_checked("#gem_g_f")
                assert page.is_checked("#gem_r_hisp")
                assert not page.is_checked("#gem_r_asian"), "Asian (not Hispanic or Latino) was wrongly checked!"
                assert not page.is_checked("#gem_r_white"), "White (not Hispanic or Latino) was wrongly checked!"
                assert page.is_checked("#gem_vet_n") and not page.is_checked("#gem_vet_y")
                gem_resume = page.eval_on_selector("#gem_resume", "el => el.files[0]?.name || ''")
                gem_cover = page.eval_on_selector("#gem_cover", "el => el.files.length")
                assert gem_resume == "resume-v5.pdf", f"Gem hidden Resume file input not attached: {gem_resume!r}"
                assert gem_cover == 0, "Gem Cover letter file input should NOT receive resume!"
                gem_status = page.evaluate(
                    "() => document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || ''"
                )
                assert "Failed 0" in gem_status, f"Gem should have 0 failures, got: {gem_status!r}"
                print("[PASS] Gem: CSS-in-JS sibling labels, nameless radio/checkbox grouping, EEO race, grad date, major textarea, resume PDF")

                # ── TEST 5c: Active autofilling status + Stop button cancellation on multi-step Workday fixture ──
                page.goto(f"{fixture_base}/workday.html", wait_until="networkidle")
                wait_overlay_ready(page)
                time.sleep(0.3)
                click_overlay(page, "btnFill")
                page.wait_for_function(
                    """() => {
                        const sr = document.getElementById('jh-autofill-root')?.shadowRoot;
                        if (!sr) return false;
                        const panel = sr.getElementById('panel');
                        const stopBtn = sr.getElementById('btnStop');
                        const pill = sr.getElementById('runningPill');
                        const status = sr.getElementById('statusBox');
                        return Boolean(
                            panel?.classList.contains('autofilling') &&
                            stopBtn && stopBtn.style.display !== 'none' && !stopBtn.disabled &&
                            pill && getComputedStyle(pill).display !== 'none' &&
                            status?.classList.contains('running')
                        );
                    }""",
                    timeout=3000,
                )
                time.sleep(0.45)
                click_overlay(page, "btnStop")
                page.wait_for_function(
                    """() => {
                        const sr = document.getElementById('jh-autofill-root')?.shadowRoot;
                        if (!sr) return false;
                        const panel = sr.getElementById('panel');
                        const stopBtn = sr.getElementById('btnStop');
                        const fillBtn = sr.getElementById('btnFill');
                        const status = sr.getElementById('statusBox');
                        return Boolean(
                            !panel?.classList.contains('autofilling') &&
                            stopBtn?.style.display === 'none' &&
                            fillBtn?.style.display !== 'none' && !fillBtn.disabled &&
                            (status?.textContent || '').startsWith('Stopped') &&
                            status?.classList.contains('warn')
                        );
                    }""",
                    timeout=3000,
                )
                chips_right_after_stop = page.locator('#skills_chips [data-automation-id="selectedItem"]').count()
                assert chips_right_after_stop < 10, f"Stop did not abort before all 10 skills filled: {chips_right_after_stop}"
                time.sleep(0.8)
                chips_later = page.locator('#skills_chips [data-automation-id="selectedItem"]').count()
                assert chips_later == chips_right_after_stop, f"Autofill kept mutating DOM after Stop ({chips_right_after_stop} -> {chips_later})!"
                # Verify Autofill Page can cleanly resume/run again after being stopped
                click_overlay(page, "btnFill")
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                    timeout=30000,
                )
                assert page.locator('#skills_chips [data-automation-id="selectedItem"]').count() == 10
                assert page.input_value("#webAddress-1--url") == "https://alexrivera.test"
                assert page.locator('#website_panels input[name="url"]').count() == 1, "Repeat fill duplicated Websites panel!"
                print("[PASS] Stop button: live autofilling indicator, immediate cancellation, no post-stop mutation, clean resume")

                # ── TEST 6: False-positive guard (Google search & generic non-app pages with "intern" + textareas) ──
                google_search_html = """<!DOCTYPE html>
                <html lang="en">
                <head><meta charset="UTF-8"><title>top amazon swe intern leetcode questions - Google Search</title></head>
                <body>
                  <form action="/search" role="search">
                    <textarea name="q" aria-label="Search" role="combobox">top amazon swe intern leetcode questions</textarea>
                  </form>
                  <main>
                    <p>AI Overview: Top Amazon SWE intern LeetCode questions.</p>
                    <textarea placeholder="Ask anything" aria-label="Ask anything"></textarea>
                  </main>
                </body>
                </html>"""
                generic_blog_html = """<!DOCTYPE html>
                <html lang="en">
                <head><meta charset="UTF-8"><title>My Amazon SWE Intern Interview Guide</title></head>
                <body>
                  <textarea aria-label="Search site" role="searchbox"></textarea>
                  <textarea placeholder="Leave a comment" aria-label="Comment"></textarea>
                  <textarea placeholder="Ask a follow-up question" aria-label="Follow-up"></textarea>
                </body>
                </html>"""
                generic_app_html = """<!DOCTYPE html>
                <html lang="en">
                <head><meta charset="UTF-8"><title>Software Engineer Intern Application - StartupCo</title></head>
                <body>
                  <header><textarea role="searchbox" aria-label="Search roles"></textarea></header>
                  <form>
                    <label for="g_fn">First Name</label><input id="g_fn" type="text" autocomplete="given-name" />
                    <label for="g_em">Email</label><input id="g_em" type="email" />
                    <label for="g_sec_phone">Secondary Phone</label><input id="g_sec_phone" type="tel" />
                    <label for="g_country_reg">Country/Region</label>
                    <select id="g_country_reg"><option value="">Select</option><option value="US">United States</option><option value="CA">Canada</option></select>
                    <label for="g_ret_prog">Will you be returning to an undergraduate or graduate program after the internship if selected?</label>
                    <select id="g_ret_prog"><option value="">Select</option><option value="Yes">Yes</option><option value="No">No</option></select>
                    <label for="g_comp">What is your desired compensation?</label><input id="g_comp" type="text" oninput="this.value = this.value.replace(/[^0-9]/g, '')" />
                    <label for="g_why">Why do you want to join StartupCo?</label><textarea id="g_why"></textarea>
                  </form>
                </body>
                </html>"""

                def mock_false_positive_routes(route):
                    url = route.request.url
                    if url.startswith("https://www.google.com/search"):
                        return route.fulfill(status=200, content_type="text/html", body=google_search_html)
                    if url.startswith("https://example-blog.test/intern-guide"):
                        return route.fulfill(status=200, content_type="text/html", body=generic_blog_html)
                    if url.startswith("https://startupco.test/careers/apply") or url.startswith("https://join.example-firm.test/hiring"):
                        return route.fulfill(status=200, content_type="text/html", body=generic_app_html)
                    if route.request.method in ("POST", "PUT", "PATCH") and "127.0.0.1" not in url:
                        return route.abort()
                    return route.continue_()

                page.unroute("**/*")
                page.route("**/*", mock_false_positive_routes)

                page.goto("https://www.google.com/search?q=top+amazon+swe+intern+leetcode+questions", wait_until="domcontentloaded")
                time.sleep(0.9)
                assert page.locator("#jh-autofill-root").count() == 0, "Overlay wrongly appeared on Google Search!"
                assert page.locator("[data-jh-draft-bar]").count() == 0, "Draft buttons wrongly appeared on Google Search!"

                page.goto("https://example-blog.test/intern-guide", wait_until="domcontentloaded")
                time.sleep(0.9)
                assert page.locator("#jh-autofill-root").count() == 0, "Overlay wrongly appeared on non-app blog page!"
                assert page.locator("[data-jh-draft-bar]").count() == 0, "Draft buttons wrongly appeared on non-app blog page!"

                page.goto("https://startupco.test/careers/apply", wait_until="domcontentloaded")
                wait_overlay_ready(page)
                time.sleep(0.3)
                assert page.locator("[data-jh-draft-bar]").count() == 1, "Expected 1 Draft button on real Generic app (not on searchbox)!"
                # Verify numeric-stripping compensation input ("$90,000" -> "90000") passes read-back without failed_to_stick
                click_overlay(page, "btnFill")
                page.wait_for_function(
                    "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                    timeout=8000,
                )
                assert page.input_value("#g_comp") == "90000"
                assert page.input_value("#g_sec_phone") == "", "Secondary Phone trap was wrongly filled!"
                assert page.input_value("#g_country_reg") == "US", f"Country/Region wrongly matched state instead of country: {page.input_value('#g_country_reg')!r}"
                assert page.input_value("#g_ret_prog") == "Yes", f"Returning to undergraduate program failed: {page.input_value('#g_ret_prog')!r}"
                assert "Failed 0" in get_overlay_status(page), f"Numeric-stripped salary wrongly flagged failed_to_stick: {get_overlay_status(page)!r}"

                # Verify custom `/hiring` career pages (e.g. join.kittelson.com/hiring) activate Generic overlay + Draft bar
                page.goto("https://join.example-firm.test/hiring", wait_until="domcontentloaded")
                wait_overlay_ready(page)
                time.sleep(0.3)
                assert page.locator("[data-jh-draft-bar]").count() == 1, "Expected Draft bar on /hiring application page!"

                # Verify close (×) button removes overlay + inline draft bars and stays dismissed across DOM mutations
                click_overlay(page, "btnClose")
                assert page.locator("#jh-autofill-root").count() == 0, "Overlay did not close!"
                assert page.locator("[data-jh-draft-bar]").count() == 0, "Inline Draft bars were not removed on close!"
                page.evaluate("() => { const d = document.createElement('div'); d.textContent = 'mutate'; document.body.appendChild(d); }")
                time.sleep(0.6)
                assert page.locator("#jh-autofill-root").count() == 0, "Overlay re-appeared after close!"
                assert page.locator("[data-jh-draft-bar]").count() == 0, "Draft bars re-appeared after close!"
                print("[PASS] Generic false-positive guard + overlay close (×) button")

                print("\nALL TIER 1 E2E FIXTURE TESTS PASSED!")
            finally:
                ctx.close()
    finally:
        if fixture_srv:
            fixture_srv.shutdown()
        if bridge_srv:
            bridge_srv.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
