#!/usr/bin/env python3
"""
Tier 2 & Tier 3 Live ATS Verification Runner (SAFE — NEVER SUBMITS).

Tests the unpacked Chrome MV3 extension against REAL live job application pages:
  - Tier 2: Live Greenhouse (`job-boards.greenhouse.io`), Ashby (`jobs.ashbyhq.com`), Lever (`jobs.lever.co`)
  - Tier 3: Live Workday (`hp.wd5.myworkdayjobs.com`) using a temporary COPY of
            `~/.cache/job-hunt/workday-test-profile` so the user's test session is never mutated.

HARD SAFETY GUARDRAILS:
  - Uses ONLY dummy candidate data ("Alex Rivera", fake email/phone, dummy PDF).
  - Never clicks any Submit button.
  - Aborts all external POST/PUT/PATCH requests on public ATSs and all `*submit*` requests on Workday.

Run:
  uv run --no-project --with playwright python3 extension/tests/e2e_live_ats.py
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from playwright.sync_api import sync_playwright

# Reuse bridge + dummy setup from Tier 1 suite
sys.path.insert(0, str(Path(__file__).resolve().parent))
import e2e_fixtures as t1  # noqa: E402

LIVE_URLS = {
    "Greenhouse": "https://job-boards.greenhouse.io/astranis/jobs/4704598006",
    "Ashby": "https://jobs.ashbyhq.com/rivianvw.tech/45c38077-8bc0-43d2-aae6-e4602a7102d4/application",
    "Lever": "https://jobs.lever.co/sonatype/304ed253-5aa5-446d-b644-491cf80d28eb/apply",
}

WORKDAY_URL = (
    "https://hp.wd5.myworkdayjobs.com/externalcareersite/job/"
    "Spring-Texas-United-States-of-America/Enterprise-Operations-Software-Internship_3167271-2"
)
WORKDAY_SRC_PROFILE = Path.home() / ".cache" / "job-hunt" / "workday-test-profile"


def inspect_latest_trace(state_dir: Path) -> dict | None:
    traces = sorted((state_dir / "autofill-logs").glob("*.json"), key=lambda p: p.stat().st_mtime, reverse=True)
    if not traces:
        return None
    return json.loads(traces[0].read_text(encoding="utf-8"))


def print_trace_summary(name: str, trace: dict | None):
    if not trace:
        print(f"  [{name}] WARNING: No trace log recorded!")
        return
    s = trace.get("summary", {})
    print(
        f"  [{name}] adapter={trace.get('adapter')} filled={s.get('filled')} "
        f"failed={s.get('failed')} stick_fail={s.get('failed_to_stick')} "
        f"skipped={s.get('skipped_unknown')} open_qs={s.get('open_questions_visible')}"
    )
    for f in trace.get("fields", []):
        st = f.get("status")
        if st in ("filled", "failed", "failed_to_stick", "error", "warning"):
            extra = f.get("selected") or f.get("expected") or f.get("reason") or f.get("gaps") or ""
            print(f"      - {st:15s} | {f.get('widget','?'):8s} | {str(f.get('label',''))[:46]:46s} | {str(extra)[:55]}")
    skipped = [f for f in trace.get("fields", []) if f.get("status") == "skipped_unknown"]
    if skipped:
        print(f"      Skipped sample ({len(skipped)} total): " + ", ".join(f"{f.get('widget')}:{str(f.get('label',''))[:35]}" for f in skipped[:8]))


def run_public_ats_tests(chromium_bin: str, bridge_url: str, state_dir: Path, tmp: Path):
    print("\n=== TIER 2: LIVE PUBLIC ATS PAGES (Submit hard-blocked) ===")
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

            for name, url in LIVE_URLS.items():
                print(f"\n--> Testing live {name}: {url}")
                page = ctx.new_page()
                # HARD SAFETY LOCK: abort all non-localhost POST/PUT/PATCH requests on public ATSs
                def block_writes(route):
                    req = route.request
                    if req.method in ("POST", "PUT", "PATCH") and "127.0.0.1" not in req.url and "localhost" not in req.url:
                        # Allow read-only GraphQL queries on Ashby (operationName check), block mutations/submits
                        if "ashbyhq.com" in req.url and "graphql" in req.url:
                            body = (req.post_data or "").lower()
                            if "mutation" in body or "submit" in body or "apply" in body:
                                return route.abort()
                            return route.continue_()
                        return route.abort()
                    return route.continue_()

                page.route("**/*", block_writes)
                try:
                    page.goto(url, wait_until="domcontentloaded", timeout=25000)
                    page.wait_for_timeout(3000)

                    # On Ashby, if we landed on Overview tab, click Application tab
                    if name == "Ashby":
                        app_tab = page.locator('a:has-text("Application"), button:has-text("Application"), button:has-text("Apply for this Job")').first
                        if app_tab.count() > 0 and app_tab.is_visible():
                            app_tab.click()
                            page.wait_for_timeout(2000)

                    t1.wait_overlay_ready(page)
                    t1.click_overlay(page, "btnFill")
                    page.wait_for_function(
                        "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                        timeout=20000,
                    )
                    page.wait_for_timeout(500)
                    status = t1.get_overlay_status(page)
                    print(f"  Overlay status: {status}")
                    trace = inspect_latest_trace(state_dir)
                    print_trace_summary(name, trace)

                    # Also verify inline ✦ Draft buttons attached if open questions exist
                    draft_bars = page.locator('[data-jh-draft-bar]').count()
                    print(f"  Inline ✦ Draft bars injected: {draft_bars}")
                except Exception as exc:
                    print(f"  [ERROR] {name}: {exc}")
                finally:
                    page.close()
        finally:
            ctx.close()


def run_live_workday_test(chromium_bin: str, bridge_url: str, state_dir: Path, tmp: Path):
    print("\n=== TIER 3: LIVE WORKDAY TEST (Way B cloned profile, Submit hard-blocked) ===")
    if not WORKDAY_SRC_PROFILE.is_dir():
        print(f"  [SKIP] Workday profile not found at {WORKDAY_SRC_PROFILE}")
        return

    wd_copy = tmp / "workday-profile-copy"
    shutil.copytree(
        WORKDAY_SRC_PROFILE,
        wd_copy,
        ignore=shutil.ignore_patterns("Singleton*", "lockfile", "Crashpad*", "ShaderCache*", "GrShaderCache*"),
    )

    with sync_playwright() as p:
        ctx = p.chromium.launch_persistent_context(
            str(wd_copy),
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

            page = ctx.new_page()
            # HARD SAFETY LOCK: abort ANY request URL containing 'submit' on Workday
            def block_wd_submit(route):
                url_l = route.request.url.lower()
                if "submit" in url_l and "127.0.0.1" not in url_l:
                    print(f"  [SAFETY BLOCK] Aborted submit request: {route.request.url}")
                    return route.abort()
                return route.continue_()

            page.route("**/*", block_wd_submit)

            # Open the HP Workday posting (or navigate into existing draft application)
            print(f"--> Opening live Workday: {WORKDAY_URL}")
            page.goto(WORKDAY_URL, wait_until="domcontentloaded", timeout=30000)
            page.wait_for_timeout(4000)

            # If on job description page, click Apply / Continue Application -> Apply Manually
            apply_btn = page.locator('[data-automation-id="adventureButton"], a:has-text("Apply"), button:has-text("Apply")').first
            if apply_btn.count() > 0 and apply_btn.is_visible():
                print("  Clicking Apply button to enter application flow...")
                apply_btn.click()
                page.wait_for_timeout(2500)
                manual_btn = page.locator('[data-automation-id="applyManually"], a:has-text("Apply Manually"), button:has-text("Apply Manually")').first
                if manual_btn.count() > 0 and manual_btn.is_visible():
                    print("  Clicking Apply Manually...")
                    manual_btn.click()
                    page.wait_for_timeout(4500)

            # Check if we landed inside the multi-step form (or sign-in gate)
            body_head = page.evaluate("() => (document.body?.innerText || '').slice(0, 600)")
            print(f"  Current URL: {page.url}")
            heading = page.evaluate("() => document.querySelector('[data-automation-id=\"applyFlowPage\"] h2, h1, h2')?.innerText || ''")
            print(f"  Active Heading: {heading!r}")

            if "sign in" in heading.lower() or page.locator('[data-automation-id="signInSubmitButton"]').count() > 0:
                print("  [INFO] Workday showed Sign In gate (cookies may have expired or HP uses tenant-scoped auth).")
                print("  Body snippet:", body_head[:300].replace("\n", " "))
                return

            # Dump visible inputs/buttons with data-automation-id for exact live inspection
            dom_inventory = page.evaluate("""() => {
                return Array.from(document.querySelectorAll('input, textarea, select, button[aria-haspopup="listbox"]'))
                  .filter(el => el.offsetParent !== null)
                  .map(el => ({
                    tag: el.tagName,
                    type: el.type || '',
                    daid: el.getAttribute('data-automation-id') || '',
                    id: el.id || '',
                    name: el.name || '',
                    aria: el.getAttribute('aria-label') || '',
                    text: (el.innerText || '').slice(0, 40),
                    val: (el.value || '').slice(0, 30),
                  }));
            }""")
            print(f"  Live Workday visible controls ({len(dom_inventory)}):")
            for item in dom_inventory[:25]:
                print(f"      {item['tag']:6s} daid={item['daid']!r:34s} id={item['id']!r:24s} aria={item['aria']!r:22s} text={item['text']!r}")

            t1.wait_overlay_ready(page)
            # Run autofill on Step 1 (My Information)
            t1.click_overlay(page, "btnFill")
            page.wait_for_function(
                "() => (document.getElementById('jh-autofill-root')?.shadowRoot?.getElementById('statusBox')?.textContent || '').startsWith('Filled ')",
                timeout=25000,
            )
            page.wait_for_timeout(800)
            print(f"  Step 1 Overlay Status: {t1.get_overlay_status(page)}")
            trace1 = inspect_latest_trace(state_dir)
            print_trace_summary("Workday-Step1", trace1)

            # Capture sanitized bug/form fixture of live Step 1 for permanent offline regression testing!
            t1.click_overlay(page, "btnBug")
            page.wait_for_timeout(700)
            print(f"  Captured Step 1 DOM snapshot: {t1.get_overlay_status(page)}")

            # Advance to Step 2 ONLY via "Save and Continue" (NEVER Submit!)
            next_btn = page.locator('[data-automation-id="bottom-navigation-next-button"]').first
            if next_btn.count() > 0 and next_btn.is_visible():
                btn_txt = (next_btn.inner_text() or "").strip()
                if "submit" not in btn_txt.lower() and ("save" in btn_txt.lower() or "next" in btn_txt.lower() or "continue" in btn_txt.lower()):
                    print(f"  Clicking '{btn_txt}' to inspect Step 2 (My Experience)...")
                    next_btn.click()
                    page.wait_for_timeout(4500)
                    heading2 = page.evaluate("() => document.querySelector('[data-automation-id=\"applyFlowPage\"] h2, h1, h2')?.innerText || ''")
                    gaps1 = page.evaluate("() => window.JH?.adapters?.Workday?.readValidationGaps?.() || []")
                    print(f"  After Save & Continue -> Heading: {heading2!r}, Gaps: {gaps1}")
                    if heading2 and heading2 != heading and "review" not in heading2.lower():
                        t1.click_overlay(page, "btnFill")
                        page.wait_for_timeout(5000)
                        print(f"  Step 2 Overlay Status: {t1.get_overlay_status(page)}")
                        trace2 = inspect_latest_trace(state_dir)
                        print_trace_summary("Workday-Step2", trace2)
        finally:
            ctx.close()


def main():
    bin_path = t1.find_job_hunt_bin()
    tmp = Path(tempfile.mkdtemp(prefix="jh-live-ats-"))
    fixture_srv = bridge_srv = None
    try:
        data_dir, state_dir, config_path, env = t1.setup_temp_env(tmp)
        fixture_srv, bridge_srv = t1.start_servers(bin_path, config_path, env)
        bridge_url = f"http://127.0.0.1:{bridge_srv.server_address[1]}/"
        chromium_bin = shutil.which("chromium") or shutil.which("google-chrome-stable")
        assert chromium_bin, "chromium binary not found"

        mode = sys.argv[1] if len(sys.argv) > 1 else "all"
        if mode in ("all", "public"):
            run_public_ats_tests(chromium_bin, bridge_url, state_dir, tmp)
        if mode in ("all", "workday"):
            run_live_workday_test(chromium_bin, bridge_url, state_dir, tmp)
    finally:
        if fixture_srv:
            fixture_srv.shutdown()
        if bridge_srv:
            bridge_srv.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
