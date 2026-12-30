"""Read the live a16z results through the public Show more jobs control."""
import json
import re
import shutil
import sys
import time

from playwright.sync_api import sync_playwright

CARD_SELECTOR = "article:has(h2 a[href*='/jobs/'])"
COUNTER_RE = re.compile(r"([\d,]+)(\+?)\s+jobs?\b")
MORE_RE = re.compile(r"^\s*Show more jobs\s*$")


def read_total(counter, fallback=None, timeout=15000):
    if fallback is not None and counter.count() == 0:
        return fallback
    try:
        text = counter.inner_text(timeout=timeout if fallback is None else 2000)
    except Exception:
        if fallback is not None:
            return fallback
        raise
    match = COUNTER_RE.search(text)
    if not match:
        if fallback is not None:
            return fallback
        raise ValueError(f"Could not parse job count from {text!r}")
    return int(match.group(1).replace(",", "")), not bool(match.group(2))


def collect(page, delay):
    cards = page.locator(CARD_SELECTOR)
    more = page.locator("button").filter(has_text=MORE_RE).first
    alert = page.locator('p[role="alert"]')
    counter = page.locator('p[aria-live="polite"]').filter(has_text=COUNTER_RE).first
    initial_total, exact = read_total(counter, timeout=15000)
    live_total = initial_total
    exhausted = False
    warning = None
    seen_button = False
    retries = 0
    clicks = 0
    try:
        if cards.count() < live_total and more.count() == 0:
            more.wait_for(state="visible", timeout=10000)
        while True:
            live_total, exact = read_total(counter, fallback=(live_total, exact))
            if more.count() == 0:
                if seen_button or cards.count() >= live_total:
                    exhausted = True
                else:
                    warning = f"Show more button missing at {cards.count()} of {live_total} cards"
                break

            seen_button = True
            if clicks >= max(200, (live_total // 10) + 50):
                warning = f"Show more exceeded click limit at {cards.count()} of {live_total} cards"
                break

            count = cards.count()
            if delay > 0:
                time.sleep(delay)
            if more.count() == 0:
                exhausted = True
                break
            if alert.count() > 0:
                alert.evaluate_all("els => els.forEach(e => { e.dataset.a16zSeen = '1'; })")
            more.evaluate("el => { el.dataset.a16zMore = '1'; }")
            more.click(timeout=12000)
            clicks += 1

            page.wait_for_function(
                """([prev, cardSel]) => {
                    const btn = document.querySelector('button[data-a16z-more="1"]');
                    const btns = Array.from(document.querySelectorAll("button"));
                    const loading = (btn && btn.disabled)
                        || btns.some(b => b.disabled && /loading/i.test(b.textContent || ""));
                    if (loading) return false;
                    const hasMore = btns.some(b => (b.textContent || "").trim() === "Show more jobs");
                    const count = document.querySelectorAll(cardSel).length;
                    const freshAlert = document.querySelector('p[role="alert"]:not([data-a16z-seen])');
                    return !hasMore || count > prev || freshAlert !== null;
                }""",
                arg=[count, CARD_SELECTOR],
                timeout=15000,
            )

            live_total, exact = read_total(counter, fallback=(live_total, exact))
            if cards.count() == count and more.count() > 0:
                fresh_alert = page.locator('p[role="alert"]:not([data-a16z-seen])')
                alert_text = ""
                if fresh_alert.count() > 0:
                    try:
                        alert_text = fresh_alert.first.inner_text(timeout=1000).strip()
                    except Exception:
                        pass
                if retries < 2:
                    retries += 1
                    time.sleep(max(1.0, delay * 4))
                    continue
                reason = alert_text or "no new cards added"
                warning = f"Show more stopped at {cards.count()} of {live_total} cards ({reason})"
                break

            retries = 0
    except Exception as exc:
        live_total, exact = read_total(counter, fallback=(live_total, exact))
        warning = f"Show more stopped at {cards.count()} of {live_total} cards ({type(exc).__name__})"

    return {
        "initial_total": initial_total,
        "total": live_total,
        "exact": exact,
        "cards": cards.count(),
        "exhausted": exhausted,
        "html": cards.evaluate_all("els => els.map(e => e.outerHTML).join('')"),
        "warning": warning,
    }


def is_clean_match(result):
    if not result["exhausted"] or result["warning"] is not None:
        return False
    initial = result["initial_total"]
    total = result["total"]
    tolerance = max(5, initial // 100)
    if total < initial and initial - total > tolerance:
        return False
    if result["exact"]:
        return result["cards"] == total
    return result["cards"] >= total


def _score(result):
    return (is_clean_match(result), result["warning"] is None, result["cards"])


def collect_with_retry(page, url, delay):
    best = None
    for attempt in range(2):
        try:
            page.goto(url, wait_until="domcontentloaded", timeout=30000)
            try:
                page.wait_for_load_state("load", timeout=10000)
            except Exception:
                pass
            result = collect(page, delay)
        except Exception:
            if attempt == 0:
                time.sleep(max(1.0, delay * 4))
                continue
            if best is not None:
                return best
            raise
        if best is None or _score(result) > _score(best):
            best = result
        if is_clean_match(result):
            return result
        if attempt == 0:
            time.sleep(max(1.0, delay * 4))
    return best


if __name__ == "__main__":
    with sync_playwright() as driver:
        browser = driver.chromium.launch(
            executable_path=shutil.which("chromium"),
            headless=True,
            chromium_sandbox=True,
        )
        try:
            page = browser.new_page()
            print(json.dumps(collect_with_retry(page, sys.argv[1], int(sys.argv[2]) / 1000)))
        finally:
            browser.close()
