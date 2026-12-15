"""Read a job-hunt snapshot, preserving rank and omitting contacts and notes."""
import argparse
import csv
import json
import os
import sys
import tomllib
from collections import Counter
from datetime import date
from pathlib import Path


def user_config():
    fallback = "~/Library/Application Support" if sys.platform == "darwin" else "~/.config"
    root = Path(os.environ.get("XDG_CONFIG_HOME") or fallback).expanduser()
    return root / "job-hunt/config.toml"


def rows(path):
    try:
        with path.open(encoding="utf-8-sig", newline="") as source:
            return list(csv.DictReader(source))
    except FileNotFoundError:
        # The CLI creates each table only when its first writer runs.
        return []


def coverage(log):
    if not log.is_file():
        return {}
    latest = {}
    with log.open(encoding="utf-8") as source:
        for line in source:
            if not line.strip():
                continue
            run = json.loads(line)
            command = run["command"]
            if command in ("scan", "discover"):
                sources = run["sources"]
                latest[command] = {
                    "finished_at": run.get("finished_at"),
                    "counts": Counter(s["status"] for s in sources),
                    "issues": [
                        [s["source_name"], s["status"], s.get("http_status")]
                        for s in sources if s["status"] != "ok"
                    ],
                }
    return latest


def pick(items, fields, limit):
    return [{key: row[key] for key in fields.split()} for row in items[:limit]]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=user_config(),
                        help="Config path (defaults to the per-user job-hunt config)")
    parser.add_argument("--limit", type=int, default=5)
    order = parser.add_mutually_exclusive_group()
    order.add_argument("--newest", action="store_true", help="Newest by job first_seen and startup signal_date")
    order.add_argument("--posted", action="store_true", help="Newest by posting date, startup order unchanged")
    parser.add_argument("--remote", action="store_true", help="Filter postings only")
    parser.add_argument("--since", type=date.fromisoformat, help="First seen on or after YYYY-MM-DD, postings only")
    args = parser.parse_args()
    if args.limit < 0:
        parser.error("--limit must be nonnegative")
    with args.config.expanduser().open("rb") as config:
        paths = tomllib.load(config).get("paths", {})
    data = Path(paths.get("data_dir", "~/Work/notes/internship")).expanduser()
    state_home = Path(os.environ.get("XDG_STATE_HOME") or "~/.local/state")
    state = Path(paths.get("state_dir", state_home / "job-hunt")).expanduser()
    postings = rows(data / "postings.csv")
    leads = rows(data / "outreach.csv")
    matches = [
        row for row in postings if row["status"] == "new"
        and (not args.remote or row["remote"].lower() == "true")
        and (not args.since or row["first_seen"] >= args.since.isoformat())
    ]
    new_leads = [row for row in leads if row["status"] == "new"]
    if args.newest:
        matches.sort(key=lambda row: row["first_seen"], reverse=True)
        new_leads.sort(key=lambda row: row["signal_date"], reverse=True)
    elif args.posted:
        matches.sort(key=lambda row: row["posted"], reverse=True)
    for row in matches:
        sources = [part.strip() for part in row["sources"].split(";") if part.strip()]
        row["saved_only"] = bool(sources) and all(part.startswith("ats:") for part in sources)
    tables = ["postings.csv", "outreach.csv", "applications.csv"]
    report = {
        "missing_files": [name for name in tables if not (data / name).is_file()],
        "saved_coverage": coverage(state / "logs/runs.jsonl"),
        "applications": len(rows(data / "applications.csv")),
        "postings": Counter(row["status"] for row in postings),
        "matching_new_postings": len(matches),
        "saved_only_new_postings": sum(row["saved_only"] for row in matches),
        "jobs": pick(matches, "company title locations seasons posted first_seen url saved_only", args.limit),
        "outreach": Counter(row["status"] for row in leads),
        "leads": pick(new_leads,
                      "company website stage_or_batch signal_date source", args.limit),
    }
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError) as error:
        raise SystemExit(f"Cannot read the job-hunt snapshot ({error})") from None
