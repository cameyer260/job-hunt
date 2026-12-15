#!/usr/bin/env python3
"""Install a self-contained Job Hunt skill and optionally link agent skill directories."""
import argparse
import os
import shutil
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[1] / "skills" / "job-hunt"
HOME = Path.home()
SHARED = HOME / ".agents/skills/job-hunt"
# The parent of each skills directory identifies an installed harness for --all.
ROOTS = {
    "codex": Path(os.environ.get("CODEX_HOME") or HOME / ".codex").expanduser(),
    "claude": HOME / ".claude",
    "agy": HOME / ".gemini/config",
    "gemini": HOME / ".gemini",
    "pi": HOME / ".pi/agent",
    "grok": HOME / ".grok",
    "cursor": HOME / ".cursor",
    "copilot": HOME / ".copilot",
    "opencode": HOME / ".config/opencode",
    "hermes": HOME / ".hermes",
    "kilo": HOME / ".config/kilo",
    "qwen": HOME / ".qwen",
    "kiro": HOME / ".kiro",
    "kimi": HOME / ".kimi-code",
    "omp": HOME / ".omp/agent",
    "dsh": HOME / ".dsh",
    "devin": HOME / ".config/devin",
}


def install():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("harness", nargs="*", help="Optional link targets (" + ", ".join(ROOTS) + ")")
    parser.add_argument("--all", action="store_true", help="Link all known harnesses whose folders exist")
    parser.add_argument("--skills-dir", type=Path, action="append", default=[],
                        help="Additional skills directory to link into (repeatable)")
    args = parser.parse_args()
    names = set(args.harness)
    if unknown := names.difference(ROOTS):
        parser.error("Unknown harness " + ", ".join(sorted(unknown)))
    if args.all:
        names.update(name for name, root in ROOTS.items() if root.is_dir())

    dirs = [ROOTS[name] / "skills" for name in sorted(names)] + args.skills_dir
    # Resolve parent directories because two harnesses can share a skills folder.
    links = {d.expanduser().resolve() / SHARED.name for d in dirs}
    links.discard(SHARED.parent.resolve() / SHARED.name)

    # Check every destination before writing. Never replace a user's custom skill.
    if SHARED.exists() or SHARED.is_symlink():
        for src in SOURCE.rglob("*"):
            if src.is_file() and "__pycache__" not in src.parts:
                dest = SHARED / src.relative_to(SOURCE)
                if not dest.is_file() or dest.read_bytes() != src.read_bytes():
                    parser.error(f"Existing skill differs at {SHARED}. Back it up or move it before installing.")
    for link in links:
        if (link.exists() or link.is_symlink()) and link.resolve() != SHARED.resolve():
            parser.error(f"Refusing to replace {link}. Review the existing skill first.")

    if not SHARED.exists():
        SHARED.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(SOURCE, SHARED, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    print(f"Shared skill  {SHARED}")
    for link in sorted(links):
        if not link.exists():
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(SHARED, target_is_directory=True)
        print(f"Linked  {link}")


if __name__ == "__main__":
    try:
        install()
    except OSError as error:
        raise SystemExit(f"Skill installation failed. {error}") from None
