"""Read the live a16z results through the public Show more jobs control."""
import json
import re
import shutil
import sys
import time

from playwright.sync_api import sync_playwright


def collect(page, delay):
    cards = page.locator("article:has(h2 a[href*='/jobs/'])")
    more = page.get_by_role("button", name="Show more jobs", exact=True)
    counter = page.locator('p[aria-live="polite"]').filter(has_text=re.compile(r"[\d,]+ jobs?\b")).first
    text = counter.inner_text(timeout=15000)
    total = int(re.search(r"[\d,]+", text)[0].replace(",", ""))
    warning = None
    try:
        while cards.count() < total:
            count = cards.count()
            time.sleep(delay)
            more.click(timeout=12000)
            cards.nth(count).wait_for(state="attached", timeout=15000)
    except Exception as exc:
        warning = f"Show more stopped at {cards.count()} of {total} cards ({type(exc).__name__})"
    return {
        "total": total,
        "html": cards.evaluate_all("els => els.map(e => e.outerHTML).join('')"),
        "warning": warning,
    }


with sync_playwright() as driver:
    browser = driver.chromium.launch(executable_path=shutil.which("chromium"), headless=True,
                                     chromium_sandbox=True)
    try:
        page = browser.new_page()
        page.goto(sys.argv[1], wait_until="domcontentloaded", timeout=30000)
        print(json.dumps(collect(page, int(sys.argv[2]) / 1000)))
    finally:
        browser.close()
