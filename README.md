# Job Hunt

Find **Summer and Fall 2027 software engineering internships**, track applications, and prepare personalized outreach to startups. Run a command or ask an agent. Review results in a local browser dashboard.

| Dashboard tab | What you’ll find | What you can do |
| --- | --- | --- |
| **Postings** | Advertised roles from GitHub internship trackers and investor job boards | Filter, open the employer’s application form, hide rows for the session, skip a role or record a submission |
| **Outreach** | Startups found through Y Combinator, SEC filings, funding news and Hacker News | Mark promising companies `go`, find contacts, review and edit draft emails |
| **Applications** | Applications you recorded or imported from Simplify | Update statuses, next steps and notes |

You submit applications and send messages yourself. Job Hunt stores your data in local CSV and Markdown files. It can run the first search without an AI account, API keys, a database or a separate web server.

[Install](#install) · [First search](#first-search) · [Daily workflow](#daily-workflow) · [Agent skill](#agent-skill) · [AI settings](#ai-settings) · [Files](#files-and-configuration) · [Troubleshooting](#troubleshooting)

## Install

Use a Linux or macOS terminal. Install the [stable Rust toolchain](https://www.rust-lang.org/tools/install) with Cargo and a system linker. On Linux this usually means the distribution’s C build tools. On macOS the Xcode Command Line Tools provide the linker. Internet access is needed to download dependencies and search job sources.

Clone the project with Git, or [download the ZIP](https://github.com/cameyer260/job-hunt/archive/refs/heads/main.zip) and open a terminal in the extracted folder containing `Cargo.toml`.

```bash
git clone https://github.com/cameyer260/job-hunt.git
cd job-hunt
```

Install the CLI from that folder.

```bash
cargo install --locked --path .
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
job-hunt --version
```

The version command should print `job-hunt 0.1.0`. If you need the `export` line in new terminals, add it to your shell startup file. The browser dashboard is built into the executable.

### Set up your tracker

Run this once from the project folder. It keeps an existing config intact.

```bash
config_root="$HOME/.config"
if [ "$(uname -s)" = Darwin ]; then config_root="$HOME/Library/Application Support"; fi
config_dir="${XDG_CONFIG_HOME:-$config_root}/job-hunt"
mkdir -p "$config_dir"
if [ ! -e "$config_dir/config.toml" ]; then
  cp config.example.toml "$config_dir/config.toml"
fi
job-hunt ai
```

`job-hunt ai` prints the selected config path and model settings without contacting a provider. The [example config](config.example.toml) saves files in `~/job-hunt-data`. Edit `[paths].data_dir` to use a different directory. The CLI creates the directory and each CSV as needed.

## First search

Try the five public GitHub trackers (Simplify, ApplyGuy, vanshb03, speedyapply and Jobright) and the Y Combinator directory. This short run skips AI, contact lookup, application imports and the larger investor boards.

```bash
job-hunt scan --sources github --no-llm-dedupe
job-hunt discover --sources yc --no-llm
job-hunt health --last 2
job-hunt ui
```

Look for five tracker rows and one YC row marked `OK`. Counts vary. Open [the dashboard](http://127.0.0.1:7474) if your browser doesn’t open automatically. **Postings** and **Outreach** now have their own results. **Applications** starts empty.

Leave the terminal running while reviewing. Press **Ctrl+C** to stop the server before using another command that edits the tracker. `job-hunt ui` reopens saved results without searching again.

## Daily workflow

For full coverage, [configure an AI CLI](#ai-settings) and set `[http].sec_user_agent` in your config to your name and contact email before using SEC discovery. Job Hunt sends that value to SEC EDGAR. For the a16z board, see [optional browser setup](#optional-browser-setup).

1. **Collect** with `job-hunt populate`. It imports the latest Simplify export if present, scans all configured job boards, discovers startups, then opens the dashboard. Use `--skip-import` to leave Downloads alone. `--no-ui` exits after the refresh.
2. **Review** advertised roles in Postings. **Apply** opens the form. Click **Applied** after submitting, **Skip** to dismiss permanently, or **Hide** to dismiss for the current browser session without editing CSVs (use **Show N hidden** or refresh to restore). In Outreach, select `go` for companies you want researched. This saves your choice and queues the lead.
3. **Prepare** from the dashboard with **Prepare all go**, or stop the server and run `job-hunt prepare`. Add [your profile](#your-profile) first. Preparation finds missing contacts, then writes missing briefs and draft emails. A newly drafted lead changes to `drafted`. The button includes approved leads across all filters. Keep the tab open until it finishes.
4. **Follow up** after you send an email yourself. Mark it `sent` to record the date and normally schedule a five-day follow-up.

With no `go` rows, `prepare` exits without calling contact or AI services. `job-hunt run` combines collection and preparation for **previously approved** leads before opening the dashboard. `populate` leaves those leads queued.

### Your profile

Before drafting, write `profile.md` in your configured data directory. The [profile template](examples/profile.md) suggests what to include. For the example data path, run these commands from the project folder, then replace the prompts with your own background.

```bash
mkdir -p "$HOME/job-hunt-data"
cp -n examples/profile.md "$HOME/job-hunt-data/profile.md"
```

Your selected model provider receives profile text, lead information and website excerpts when drafting. Include only details you want to share. Job Hunt leaves the profile unchanged.

## Agent skill

The [bundled skill](skills/job-hunt/SKILL.md) teaches a conversational agent to run the CLI, handle the dashboard, answer questions from saved data and set model defaults. **Cargo installs the CLI. The skill is optional and installs separately.** Its installer and reporting script use Python 3.11+ with the standard library only.

From the project folder, choose one installation command.

```bash
python3 scripts/install-skill.py                 # shared skill only
python3 scripts/install-skill.py codex claude    # shared skill plus named links
python3 scripts/install-skill.py --all           # link known harnesses whose folders exist
```

The installer copies the skill to `~/.agents/skills/job-hunt`. Additional targets receive symlinks to that copy. It leaves differing existing skills untouched and reports a conflict. Use `--help` for supported names or `--skills-dir PATH` for a custom skills directory. The installer does not install an AI CLI, log you in or change the model used by Job Hunt.

Start a new agent session. Try “Use the job-hunt skill to show my 15 newest saved roles” or “Refresh my job hunt and open the dashboard.” For direct verification, run the installed report from any directory.

```bash
python3 "$HOME/.agents/skills/job-hunt/scripts/summary.py" --newest --limit 5
```

The report returns JSON with counts, shortlists and recent source health. It reads local files only and omits private notes and contact details. Missing tables are listed under `missing_files`. The report uses the per-user config by default. Pass `--config PATH` to both the report and CLI for a custom tracker, including `./config.toml`.

## AI settings

The agent you chat with can differ from the AI CLI that Job Hunt runs. Install and sign in to **one** supported CLI on your `PATH` for AI-assisted work. The agent skill is optional for this too.

| `--ai` | Required executable | Headless mode |
| --- | --- | --- |
| `claude` | `claude` (Claude Code) | Print mode, tools disabled |
| `codex` | `codex` | Ephemeral read-only execution, shell and web search disabled |
| `agy` | `agy` (Antigravity) | Sandbox and native JSON schemas |
| `pi` | `pi` | Print mode, tools and extensions disabled |
| `grok` | `grok` | Single turn, empty tool list and web search disabled |
| `cursor` | `cursor-agent` | Sandboxed Ask mode in a trusted empty temporary directory |

The example uses Claude Sonnet 5.5 (`claude-sonnet-5-5`). `[ai.extract]` handles ambiguous application matches, discovery and contact extraction at medium effort. `[ai.brief]` handles drafts at high effort.

```bash
job-hunt ai                                      # inspect settings
job-hunt ai --check                              # send small synthetic test prompts
job-hunt prepare --ai codex --effort high        # one invocation
job-hunt ai --ai codex --check --save            # test and set both defaults
job-hunt ai --stage brief --ai pi --save         # change only drafting
```

Use `--model ID` and `--effort LEVEL` with values supported by your account. Switching harnesses clears inherited model and effort unless supplied. Empty strings use provider defaults. Cursor effort requires an explicit compatible model. Only `ai --save` persists changes. A failed `--check` prevents saving. Restart the dashboard to load changed defaults. Calls can consume quota.

To keep refreshing **without AI**, use `job-hunt scan --no-llm-dedupe` and `job-hunt discover --no-llm`. The latter includes SEC requests. Some sources supply fewer leads and ambiguous matches can remain marked `new`. Disabling deduplication alone on `populate` or `run` still allows AI-assisted discovery.

### Optional browser setup

The a16z board uses a **Show more jobs** button. To follow it, install `uv` and a Chromium executable named `chromium` on `PATH`. Cache the matching Playwright dependency once.

```bash
uv run --no-project --with playwright==1.66.0 python -c "import playwright"
```

The scanner runs the embedded helper with `uv --offline`. If the browser fails, the scanner keeps available HTML results and reports partial coverage. Other sources run independently.

### Optional contact services

Job Hunt first checks public sources, including company pages and GitHub. Set `GITHUB_TOKEN` for higher GitHub API limits. Set `HUNTER_API_KEY` or `APOLLO_API_KEY` for fallback contact services. These require `go` and may consume credits. The config stores environment variable names. Keep credentials outside the project.

## Files and configuration

| File under `[paths].data_dir` | Purpose |
| --- | --- |
| `postings.csv` | Ranked listings, source links, review status and notes |
| `outreach.csv` | Startup leads, contact details, approval and follow-up status |
| `applications.csv` | Actual submissions recorded through Applied or Simplify import |
| `profile.md` | Your input for drafting |
| `outreach/<slug>.md` | Editable research brief and starting email for each prepared company |

Back up this directory before moving machines. Keep it private. The project folder and skill contain no account setup or personal tracker.

Config precedence is `--config PATH`, then `./config.toml`, then the per-user file created during setup. Running without a config uses the built-in fallback `~/Work/notes/internship`. Prefer absolute paths or `~/` in TOML. Relative paths use the current working directory.

On Linux, config, cache and state use `~/.config/job-hunt`, `~/.cache/job-hunt` and `~/.local/state/job-hunt`. On macOS, config and cache use `~/Library/Application Support/job-hunt` and `~/Library/Caches/job-hunt`. State still defaults to `~/.local/state/job-hunt`. The CLI respects `XDG_CONFIG_HOME`, `XDG_CACHE_HOME` and `XDG_STATE_HOME`. See [path details](ARCHITECTURE.md#2-storage-paths).

## Command reference

| Command | Effect |
| --- | --- |
| `populate` | Import, scan, discover and open the dashboard |
| `prepare` | Enrich approved leads, then generate missing briefs |
| `run` | Refresh, prepare existing approvals and open the dashboard |
| `import [path]` | Merge a Simplify tracked-jobs export, defaulting to the newest `Simplify_Tracked_Jobs_*.csv` in `downloads_dir` |
| `scan [--sources github,vc]` | Refresh job listings. Narrow to feeds such as `simplify,jobright,getro` |
| `discover [--sources sec,rss,yc,hn]` | Refresh leads and route explicitly advertised internships to postings |
| `enrich [company]` | Find missing contacts for approved startups or select one company |
| `brief [company] [--force]` | Draft missing briefs. `--force` replaces existing drafts, including hand edits |
| `ui [--no-open] [--port 7474]` | Open saved data on localhost |
| `health --last 5` | Inspect recent source counts, failures and warnings |
| `ai` | Inspect, test or save provider settings (`--stage extract\|brief\|autofill\|both\|all`) |
| `autofill init` | Seed `autofill.json` from `profile.md` and scan `~/Documents/resume` |
| `autofill logs [--bugs]` | Inspect recent extension fill traces and captured bug snapshots |
| `autofill prune-logs` | Enforce rolling TTL & file-count limits on extension logs |
| `extension install` | Register Chrome/Chromium Native Messaging host (`com.job_hunt.native_host`) |

Use `job-hunt <command> --help` for options. Both `populate` and `run` support `--skip-import`, `--skip-discover`, `--no-llm-dedupe` and `--no-ui`. Naming a company with `enrich` or `brief`, or using a single row action, directly selects that lead even without `go`. Existing drafts are reused unless explicitly replaced.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Command missing | Check `cargo install --list` and your Cargo bin directory on `PATH`. The agent’s shell also needs that directory. |
| Blank or unexpected tracker | Run `job-hunt ai` and inspect the config path and `[paths].data_dir`. Run the first search if the folder is new. |
| Browser fails to open or port is busy | Use `job-hunt ui --no-open --port 7475` and visit the printed URL. Keep a single writer per tracker. |
| A source failed or returned partial results | Run `job-hunt health --last 5`. Check the latest scan and discovery separately in `logs/runs.jsonl` under the state directory. Large boards can take several minutes. |
| Missing drafts | Check `go` status, a nonempty `profile.md` and `job-hunt ai --stage brief --check`. |
| Skill missing | Run the installer with the harness name, check the printed link and restart the agent session. |

`new` means awaiting review. By default `[filters].us_only = true` filters out clearly non-US postings, discovered startups, and unreviewed (`new`) rows in the dashboard API (set `us_only = false` in `config.toml` to include international locations). Within kept results, ranking uses the latest posting or update date, role fit, then location preference. The hiring season and location preference order are currently defined in [filter.rs](src/pipeline/filter.rs) and [rank.rs](src/pipeline/rank.rs). Changing `seasonless_min_posted` affects only listings with no season specified.

Failed, partial, skipped or rolling-window feeds (such as Jobright’s 100-row rolling table) cannot by themselves close a missing listing. Historical `ats:`-only rows labeled **Saved only** have no active feed. Verify availability on the employer site. Review estimated funding and contact confidence before sending a message. Matched postings can differ in count from submitted applications.

## Updates and development

If you cloned the repository, run `git pull --ff-only` in the project folder. If you downloaded a ZIP, extract a fresh copy. From the updated folder, run `cargo install --locked --path . --force` to replace the executable. Keep your config and tracker. To upgrade a changed skill, move the existing `~/.agents/skills/job-hunt` folder to a backup location first, then rerun the installer. Existing links to the shared path will work again.

```bash
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
python3 -m unittest discover -s tests -p 'test_*.py'
```

Optional live discovery evaluations use Claude and public fixtures. Run `cargo test --locked --test eval_discovery -- --ignored --nocapture` if you want to use provider quota.

- [Architecture and pipeline diagrams](ARCHITECTURE.md) document the code, file schemas, sources and failure handling.
- [Discovery evaluations](tests/eval/README.md) explain the labeled test cases and measured precision and recall.
- [Product requirements](PRD.md) explain filtering, ranking and design decisions.

## Chrome autofill extension (`extension/`)

A local-first Chrome Manifest V3 extension lives in [extension/](extension/) and talks directly to `job-hunt native-host` via Chrome Native Messaging (spawning per request under a shared OS file lock—never leaving `job-hunt ui` running in the background).

```bash
job-hunt autofill init                                        # seed autofill.json from profile.md + ~/Documents/resume
job-hunt extension install --extension-dir ./extension        # register Chrome/Chromium Native Messaging host
job-hunt ai --stage autofill --check                          # verify [ai.autofill] harness
```

Then open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select `extension/`. To run the automated Playwright extension test suite:

```bash
uv run --no-project --with playwright python3 extension/tests/e2e_fixtures.py
```
