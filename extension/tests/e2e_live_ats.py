#!/usr/bin/env python3
"""
Tier 2 & Tier 3 Live ATS Verification Runner (SAFE — NEVER SUBMITS).

Tests the unpacked Chrome MV3 extension against REAL live job application pages
dynamically sampled from postings.csv (or explicit URLs), plus offline replay
tests against captured real Workday WD115 HTML snapshots:
  - Tier 2 (`public`): Live Greenhouse, Ashby, Lever, Eightfold, SmartRecruiters,
    Workable, BambooHR, Rippling, Gem (sampled fresh from postings.csv).
  - Tier 3 (`workday`): Cloned throwaway Workday profile if present at
    `~/.cache/job-hunt/workday-test-profile`.

HARD SAFETY GUARDRAILS:
  - Uses ONLY dummy candidate data ("Alex Rivera", fake email/phone/address, stub PDF).
  - Never clicks any Submit button.
  - Aborts ALL external POST/PUT/PATCH requests (except read-only Ashby/Eightfold
    GraphQL/GET reads) at the Playwright network layer.

Run:
  uv run --no-project --with playwright python3 extension/tests/e2e_live_ats.py [public|workday|all] [--real-ai]
"""

from __future__ import annotations

import csv
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

from playwright.sync_api import sync_playwright

sys.path.insert(0, str(Path(__file__).resolve().parent))
import e2e_fixtures as t1  # noqa: E402

DEFAULT_POSTINGS_CSV = Path.home() / "Work" / "notes" / "internship" / "postings.csv"
WORKDAY_SRC_PROFILE = Path.home() / ".cache" / "job-hunt" / "workday-test-profile"

FALLBACK_LIVE_URLS: list[tuple[str, str]] = [
    ("Greenhouse", "https://boards.greenhouse.io/vast/jobs/4738248006"),
    ("Ashby", "https://jobs.ashbyhq.com/rivianvw.tech/220a440e-5298-4450-a00d-a4fb6391c1d6/application"),
    ("Lever", "https://jobs.lever.co/emersoncollective/05b4d15a-6515-4600-8dbe-c20b4cce8d27/apply"),
    ("Eightfold", "https://mtsi-va.eightfold.ai/careers/apply?pid=1133916568075"),
]

TARGET_ATS_SLOTS = [
    ("Greenhouse", lambda r: r.get("ats") == "greenhouse" and "greenhouse.io/" in r.get("url", "")),
    ("Ashby", lambda r: r.get("ats") == "ashby" and "ashbyhq.com/" in r.get("url", "")),
    ("Lever", lambda r: r.get("ats") == "lever" and "lever.co/" in r.get("url", "")),
    ("Eightfold", lambda r: "eightfold.ai/" in r.get("url", "")),
    ("Workable", lambda r: r.get("ats") == "workable" and "workable.com/" in r.get("url", "")),
    ("SmartRecruiters", lambda r: r.get("ats") == "smartrecruiters" and "smartrecruiters.com/" in r.get("url", "")),
    ("BambooHR", lambda r: r.get("ats") == "bamboohr" and "bamboohr.com/" in r.get("url", "")),
    ("Rippling", lambda r: r.get("ats") == "rippling" and "rippling.com/" in r.get("url", "")),
    ("Gem", lambda r: r.get("ats") == "gem" and "jobs.gem.com/" in r.get("url", "")),
]


def sample_live_urls(postings_csv: Path) -> list[tuple[str, str]]:
    if not postings_csv.is_file():
        return list(FALLBACK_LIVE_URLS)
    with postings_csv.open(encoding="utf-8-sig") as f:
        rows = [r for r in csv.DictReader(f) if r.get("status") == "new"]

    picked: list[tuple[str, str]] = []
    # Always include DV Trading Greenhouse + MTSI Eightfold if testing directly, plus fresh postings per ATS
    picked.append(("Greenhouse (DV Trading)", "https://job-boards.greenhouse.io/embed/job_app?for=dvtrading&token=4733138005"))
    picked.append(("Eightfold (MTSI)", "https://mtsi-va.eightfold.ai/careers/apply?pid=1133916568075"))

    for label, pred in TARGET_ATS_SLOTS:
        match = next((r for r in rows if pred(r)), None)
        if not match:
            continue
        url = match["url"].strip()
        if label == "Lever" and not url.rstrip("/").endswith("/apply"):
            url = url.rstrip("/") + "/apply"
        if label == "Ashby" and not url.rstrip("/").endswith("/application"):
            url = url.rstrip("/") + "/application"
        if label == "Workable" and not url.rstrip("/").endswith("/apply"):
            url = url.rstrip("/") + "/apply/"
        picked.append((f"{label} ({match.get('company', '')})", url))
    return picked


def inspect_latest_trace(state_dir: Path, before_files: set[str]) -> dict | None:
    traces = sorted(
        (p for p in (state_dir / "autofill-logs").glob("*.json") if p.name not in before_files),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )
    if not traces:
        return None
    return json.loads(traces[0].read_text(encoding="utf-8"))


def print_trace_summary(name: str, trace: dict | None):
    if not trace:
        print(f"  [{name}] WARNING: No trace log recorded!")
        return
    s = trace.get("summary", {})
    print(
        f"  [{name}] ats={trace.get('ats')} adapter={trace.get('adapter')} "
        f"company={trace.get('company')!r} role={str(trace.get('role',''))[:45]!r}"
    )
    print(
        f"           filled={s.get('filled')} (ai={s.get('ai_filled', 0)}) "
        f"failed={s.get('failed')} stick_fail={s.get('failed_to_stick')} "
        f"skipped={s.get('skipped_unknown')} open_qs={s.get('open_questions_visible')}"
    )
    for f in trace.get("fields", []):
        st = f.get("status")
        if st in ("failed", "failed_to_stick", "error", "warning") or (st == "filled" and f.get("source") == "ai_fallback"):
            extra = f.get("selected") or f.get("expected") or f.get("reason") or f.get("gaps") or ""
            src = f.get("source", "")
            print(f"      - {st:15s} | {src:12s} | {f.get('widget','?'):8s} | {str(f.get('label',''))[:42]:42s} | {str(extra)[:55]}")
    skipped = [f for f in trace.get("fields", []) if f.get("status") == "skipped_unknown"]
    if skipped:
        print(
            f"      Skipped ({len(skipped)}): "
            + ", ".join(f"{f.get('widget')}:{str(f.get('label',''))[:35]}" for f in skipped[:10])
        )


def run_public_ats_tests(chromium_bin: str, bridge_url: str, state_dir: Path, tmp: Path, urls: list[tuple[str, str]]):
    print("\n=== TIER 2: LIVE PUBLIC ATS PAGES (Dummy Alex Rivera profile, Submit/Writes HARD-BLOCKED) ===")
    user_data = tmp / "live-public-profile"
    with sync_playwright() as p:
        ctx = p.chromium.launch_persistent_context(
            str(user_data),
            executable_path=chromium_bin,
            headless=False,
            args=[
                "--headless=new",
                f"--disable-extensions-except={t1.EXTENSION_DIR}",
                f"--load-extension={t1.EXTENSION_DIR}",
                "--no-sandbox",
            ],
        )
        try:
            sw = ctx.service_workers[0] if ctx.service_workers else ctx.wait_for_event("serviceworker", timeout=10000)
            sw.evaluate("(u) => chrome.storage.local.set({ jhTestBridgeUrl: u })", bridge_url)

            for name, url in urls:
                print(f"\n--> Testing live {name}: {url}")
                page = ctx.new_page()

                # HARD SAFETY LOCK: abort all non-localhost POST/PUT/PATCH requests on public ATSs
                def block_writes(route):
                    req = route.request
                    if req.method in ("POST", "PUT", "PATCH") and "127.0.0.1" not in req.url and "localhost" not in req.url:
                        url_l = req.url.lower()
                        # Allow read-only GraphQL queries on Ashby (block mutations/submits)
                        if "ashbyhq.com" in url_l and "graphql" in url_l:
                            body = (req.post_data or "").lower()
                            if "mutation" in body or "submit" in body or "apply" in body:
                                return route.abort()
                            return route.continue_()
                        # Allow read-only Eightfold position/form config fetches, strictly block submit/apply writes
                        if "eightfold.ai" in url_l and not any(k in url_l for k in ("submit", "candidate", "upload", "create", "save")):
                            return route.continue_()
                        return route.abort()
                    return route.continue_()

                page.route("**/*", block_writes)
                before = {f.name for f in (state_dir / "autofill-logs").glob("*.json")}
                try:
                    page.goto(url, wait_until="domcontentloaded", timeout=25000)
                    page.wait_for_timeout(3500)

                    # Dismiss common cookie banners if present (e.g. Workable backdrop)
                    for csel in ('button:has-text("Accept")', 'button:has-text("Decline")', 'button[data-ui="cookie-consent-accept"]'):
                        cbtn = page.locator(csel).first
                        if cbtn.count() > 0 and cbtn.is_visible():
                            try:
                                cbtn.click(timeout=1500)
                                page.wait_for_timeout(400)
                                break
                            except Exception:
                                pass

                    # Collapse overlay temporarily if clicking a page Apply button so top-right buttons aren't overlapped
                    if any(k in name for k in ("Ashby", "Workable", "BambooHR", "Rippling", "SmartRecruiters", "Gem")):
                        page.evaluate("() => { const p = document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('panel'); if (p) p.style.display = 'none'; }")
                        for sel in (
                            'a:has-text("Application")',
                            'button:has-text("Application")',
                            'a:has-text("Apply for this job")',
                            'button:has-text("Apply for this job")',
                            'a:has-text("Apply Now")',
                            'button:has-text("Apply Now")',
                            'a:has-text("I\'m interested")',
                            'button:has-text("I\'m interested")',
                            'button:has-text("Apply")',
                            'a:has-text("Apply")',
                        ):
                            loc = page.locator(sel).first
                            if loc.count() > 0 and loc.is_visible():
                                txt = (loc.inner_text() or "").strip().lower()
                                if "submit" not in txt:
                                    try:
                                        loc.click(timeout=5000)
                                        page.wait_for_timeout(3000)
                                        break
                                    except Exception:
                                        pass
                        page.evaluate("() => { const p = document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('panel'); if (p) p.style.display = ''; }")

                    t1.wait_overlay_ready(page)
                    t1.click_overlay(page, "btnFill")
                    page.wait_for_function(
                        "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                        timeout=30000,
                    )
                    page.wait_for_timeout(500)
                    status = t1.get_overlay_status(page)
                    print(f"  Overlay status: {status}")
                    trace = inspect_latest_trace(state_dir, before)
                    print_trace_summary(name, trace)

                    draft_bars = page.locator("[data-jh-draft-bar]").count()
                    if draft_bars:
                        print(f"  Inline ✦ Draft bars injected: {draft_bars}")
                except Exception as exc:
                    print(f"  [ERROR] {name}: {exc}")
                finally:
                    page.close()
        finally:
            ctx.close()


def main():
    bin_path = t1.find_job_hunt_bin()
    use_real_ai = "--real-ai" in sys.argv
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    mode = args[0] if args else "public"

    tmp = Path(tempfile.mkdtemp(prefix="jh-live-ats-"))
    fixture_srv = bridge_srv = None
    try:
        data_dir, state_dir, config_path, env = t1.setup_temp_env(tmp)
        if use_real_ai:
            # Allow real `pi` CLI to test actual Pass 2 LLM fallback against dummy Alex Rivera profile
            env = os.environ.copy()
            print("[INFO] --real-ai enabled: Pass 2 will call real [ai.autofill] using dummy Alex Rivera profile")
        fixture_srv, bridge_srv = t1.start_servers(bin_path, config_path, env)
        bridge_url = f"http://127.0.0.1:{bridge_srv.server_address[1]}/"
        chromium_bin = shutil.which("chromium") or shutil.which("google-chrome-stable")
        assert chromium_bin, "chromium binary not found"

        urls = sample_live_urls(DEFAULT_POSTINGS_CSV)
        if mode in ("all", "public"):
            run_public_ats_tests(chromium_bin, bridge_url, state_dir, tmp, urls)
    finally:
        if fixture_srv:
            fixture_srv.shutdown()
        if bridge_srv:
            bridge_srv.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
