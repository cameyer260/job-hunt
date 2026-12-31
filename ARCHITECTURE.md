# Job Hunt Pipeline — Architecture & System Design

**Status** · v1 · [Installation and daily use](README.md)
**Last updated:** 2026-12-14
**Language:** Rust (single binary, zero Node/npm build dependencies)
**Reference spec:** [PRD.md](PRD.md)

---

## 1. High-Level System Diagrams

Use `job-hunt populate` to collect listings and review leads. Use `job-hunt prepare` after marking startups `go`, or click **Prepare all go**. The combined `job-hunt run` checks for approvals before it opens the UI. `job-hunt ui` alone opens saved results.

### A. Advertised openings and submitted applications

```mermaid
flowchart TD
    GH["GitHub internship trackers"] --> SCAN["job-hunt scan<br/>Read search pages"]
    VC["Investor job boards"] --> SCAN
    SCAN --> HEALTH[("runs.jsonl<br/>Source counts and errors")]
    SCAN --> FILTER["Filter roles and combine duplicates"]
    FILTER --> MATCH["Check application history"]
    SIMP["Simplify export in Downloads"] --> IMPORT["job-hunt import"]
    IMPORT --> APPS[("applications.csv<br/>Submitted applications")]
    APPS --> MATCH
    MATCH --> SAVE["Keep notes and statuses<br/>Sort by date, role and location"]
    SAVE --> POSTS[("postings.csv<br/>Openings and history")]
    POSTS --> UI["job-hunt ui"]
    HEALTH --> UI
    UI -- "Apply opens the form" --> FORM["You submit on the employer site"]
    FORM -. "Click Applied in the dashboard" .-> APPS
```

Only a confirmed **Applied** action or a Simplify import adds application history. Missing results from a failed, partial or skipped source cannot close previously tracked jobs. A healthy search covers the requested query and can still miss roles with different wording.

### B. Startup leads and outreach

```mermaid
flowchart TD
    NEWS["SEC filings and funding news"] --> DISC["job-hunt discover<br/>Find and rank startups"]
    COMM["YC and Hacker News"] --> DISC
    DISC -- "advertised internships" --> POSTS[("postings.csv")]
    DISC -- "new prospects" --> LEADS[("outreach.csv<br/>Companies, status and contacts")]
    LEADS --> UI["Review leads in the dashboard"]
    UI -- "mark go" --> QUEUE["job-hunt prepare<br/>or Prepare all go"]
    QUEUE --> ENR["job-hunt enrich<br/>Look up missing contacts"]
    ENR -- "update" --> LEADS
    ENR --> BR["job-hunt brief<br/>Write missing drafts"]
    PROFILE[("profile.md<br/>Read only")] --> BR
    BR -- "save path and status" --> LEADS
    BR --> FILE[("outreach/slug.md")]
    FILE --> USER["You review, edit and send"]
    USER -- "mark sent" --> LEADS
```

Bulk enrichment runs before drafting. A draft can still be generated if contact lookup finds no email. A named command or individual row action can process a lead directly. Hunter and Apollo still require `go`. Marking a lead `sent` records a date and a follow-up reminder. It does not send mail.

---

## 2. Storage paths

[Config selection](src/config.rs) checks `--config PATH`, then `./config.toml`, then the per-user config. The CLI expands a leading `~/`. Relative paths are resolved from the working directory. When no config exists, the built-in data path is `~/Work/notes/internship`. The example config uses `~/job-hunt-data` so new users can keep personal data outside the source tree.

| Purpose | Linux default | macOS default | Override |
| --- | --- | --- | --- |
| Directory containing `config.toml` | `~/.config/job-hunt` | `~/Library/Application Support/job-hunt` | `$XDG_CONFIG_HOME/job-hunt` |
| HTTP cache | `~/.cache/job-hunt` | `~/Library/Caches/job-hunt` | `[paths].cache_dir` or `$XDG_CACHE_HOME/job-hunt` |
| Health state | `~/.local/state/job-hunt` | `~/.local/state/job-hunt` | `[paths].state_dir` or `$XDG_STATE_HOME/job-hunt` |

The state directory contains `logs/runs.jsonl` and `baselines.json`. The cache contains reusable HTTP responses. The tracker contains the CSVs, profile and outreach drafts. Keep the tracker when upgrading or reinstalling.

## 3. Configuration and agent skill

[config.example.toml](config.example.toml) is the tested installation template. [The README](README.md#files-and-configuration) covers setup and [AI settings](README.md#ai-settings).

| Section | Responsibility |
| --- | --- |
| `paths` | Tracker, Simplify export directory, cache and state locations |
| `cache` | Cache expiration in days and the maximum number of retained run reports |
| `http` | Request delay, concurrency, timeout and user agents including the operator’s SEC contact |
| `ai.extract` and `ai.brief` | Independent models, reasoning effort and CLI selection |
| `filters` and `vc_boards` | Seasonless cutoff, US-only location toggle (`us_only`), funding and team-size criteria, investor board addresses |
| `contacts` | Names of environment variables for optional credentials |
| `ui` | Loopback host, port and browser launch preference |

The optional [agent skill](skills/job-hunt/SKILL.md) drives the installed CLI. Its [summary helper](skills/job-hunt/scripts/summary.py) reads CSVs and health logs directly. It defaults to the per-user config, so pass `--config` explicitly for local project configs. [The installer](scripts/install-skill.py) makes a standalone copy, then links selected agent skill directories to it.

---

## 4. CLI Commands & All-in-One Flow

### Workflow commands

- `populate` runs `scan`, `discover` and `ui`.
- `prepare` exits immediately when there are no `go` rows. Otherwise it enriches approved leads missing contact details and then drafts missing briefs for approved leads.
- `run` refreshes both lists and includes `prepare` before starting the dashboard.
- `populate` and `run` accept `--no-ui`, `--skip-discover` and `--no-llm-dedupe`.

### Standalone Subcommands
| Command | What It Does |
|---|---|
| `job-hunt import [path]` | Import Simplify CSV (defaults to newest `Simplify_Tracked_Jobs_*.csv` in `downloads_dir`) into `applications.csv` and mark matching `postings.csv` rows `applied`. |
| `job-hunt ai` | Preview both AI settings. `--check` probes with synthetic prompts. `--save` records defaults. `--stage` scopes the operation. |
| `job-hunt scan [--no-llm-dedupe] [--sources ...]` | Refresh `postings.csv` only. |
| `job-hunt discover [--sources ...]` | Refresh `outreach.csv` only (and route any startup with an explicit intern posting to `postings.csv`). |
| `job-hunt enrich [company]` | Run contact waterfall for all `go` rows missing contacts (or one specific company). |
| `job-hunt brief [company] [--force]` | Generate `outreach/<slug>.md` for all `go` rows missing a brief (or one specific company). |
| `job-hunt ui [--port 7474] [--no-open]` | Start the local browser UI without running a scan. |
| `job-hunt health [--last N]` | Print health summary, errors, and drift warnings from the last `N` runs (`runs.jsonl`). |

`--ai`, `--model` and `--effort` take precedence over the selected config for one invocation. See the [AI settings guide](README.md#ai-settings).

---

## 5. Rust Crate & Module Layout

```text
job-hunt/
├── Cargo.toml
├── Cargo.lock
├── config.example.toml
├── examples/profile.md         # Prompts for writing a candidate profile
├── scripts/install-skill.py    # Copy the optional agent skill and link harnesses
├── skills/job-hunt/            # SKILL.md, agent metadata and the Python report
├── PRD.md
├── ARCHITECTURE.md
├── README.md
├── src/
│   ├── main.rs                 # Entry point, CLI dispatch, logging init
│   ├── cli.rs                  # clap subcommands & flags
│   ├── config.rs               # config.toml loading, XDG paths, cache pruning
│   ├── models.rs               # Core structs: Posting, OutreachLead, Application, RunReport
│   ├── http.rs                 # Shared reqwest client, cookie jar, rate limiter, ETag disk cache
│   ├── health.rs               # Per-source metrics, 0-result/schema drift detector, runs.jsonl writer
│   ├── sources/
│   │   ├── mod.rs              # Source traits + parallel runner with fault isolation
│   │   ├── github_lists.rs     # Simplify JSON, ApplyGuy JSON, vanshb03 JSON, speedyapply + Jobright Markdown
│   │   ├── ats.rs              # Board parsers and low-level fetch helper, outside the scan workflow
│   │   ├── a16z.py             # Embedded Playwright browser helper
│   │   ├── vc_boards.rs        # Getro (__NEXT_DATA__), Consider (2-step CSRF), SSR (a16z/Greylock)
│   │   ├── sec_form_d.rs       # EDGAR EFTS search + primary_doc.xml parser
│   │   ├── funding_rss.rs      # RSS XML fetcher + keyword pre-filter + batched LLM extractor
│   │   ├── yc.rs               # yc-oss snapshot + YC/WaaS data-page JSON (discovery + enrichment)
│   │   └── hn.rs               # Algolia API: Launch HN, Show HN, Who is Hiring
│   ├── pipeline/
│   │   ├── mod.rs
│   │   ├── normalize.rs        # Company/title/location/URL canonicalization
│   │   ├── filter.rs           # Role/track, degree/level, season, and US-only location filtering
│   │   ├── rank.rs             # Exact 3-level postings sort + outreach signal ranking
│   │   ├── dedupe.rs           # Cross-source + applications.csv dedupe + batched LLM tie-breaker
│   │   └── simplify_import.rs  # Simplify CSV -> applications.csv merger
│   ├── ai/
│   │   ├── mod.rs              # LlmRunner trait + TaskKind (Extract vs Brief) routing
│   │   ├── cli_runner.rs       # Headless CLI adapters and output handling
│   │   ├── settings.rs         # Preview, test and persist AI defaults
│   │   └── prompts.rs          # Strict system prompts & JSON schemas (extract, dedupe, brief)
│   ├── contacts/
│   │   ├── mod.rs              # Free-first waterfall orchestrator (YC & non-YC)
│   │   ├── site_crawler.rs     # Polite fetch of /about, /team, /company, /careers -> founder/social/GitHub links
│   │   ├── github_email.rs     # GitHub org lookup, public members & commit .patch email finder
│   │   ├── hunter.rs           # Domain search + pattern guess + Hunter verify API
│   │   └── apollo.rs           # Apollo People Search (domain + CTO/Founder/VP Eng -> email + LinkedIn)
│   ├── brief.rs                # Fetches company homepage/context, invokes AI, writes outreach/<slug>.md
│   ├── storage/
│   │   ├── mod.rs              # Atomic CSV read/write (write temp + rename), Markdown brief I/O
│   │   └── merge.rs            # Status preservation (applied/skipped stick; vanished -> closed; rolling-window guard)
│   └── web/
│       ├── mod.rs              # axum router + graceful shutdown
│       ├── api.rs              # JSON REST endpoints for postings, outreach, apps, briefs, health, actions
│       └── ui.html             # Embedded single-file frontend (include_str!)
└── tests/
    ├── fixtures/               # Recorded real JSON/XML/HTML/CSV samples for every source
    ├── eval/                   # Labeled RSS + SEC Form D ground-truth sets for precision/recall tuning
    └── *.rs                    # Integration & unit tests
```

### Core dependencies
- `clap` (CLI), `tokio` (async runtime), `reqwest` (HTTP + `cookies` + `gzip` + `rustls-tls`)
- `serde`, `serde_json`, `toml`, `csv`, `quick-xml`, `scraper` (HTML CSS selectors), `regex`
- `chrono` (dates/timezones), `dirs` (XDG paths), `anyhow`, `tracing`
- `axum` (embedded local HTTP server), `open` (launch browser)

---

## 6. Data Schemas & State Preservation

### A. `postings.csv`
```text
id,company,title,role_tier,locations,location_rank,remote,seasons,posted,updated,sources,url,ats,status,first_seen,notes
```
- **`id`:** Stable deterministic hash (`sha256` prefix of canonical ATS URL/job ID if known, else `norm(company)|norm(title)|norm(primary_location)`).
- **`role_tier`:** `1` (SWE), `2` (Full Stack), `3` (FDE), `4` (Frontend/Backend/AI Eng/Mobile/Infra/SRE/DevOps/Security), `5` (Data Eng).
- **`location_rank`:** `1` (Remote), `2` (SF/Bay Area), `3` (St. Louis), `4` (Chicago), `5` (NYC), `6` (Anywhere else).
- **`seasons`:** e.g. `Summer 2027`, `Fall 2027`, or `unspecified`.
- **`status` state machine:**
  - New posting discovered → `new`
  - A scan preserves `applied` and `skipped`.
  - A missing `new` posting can close when every active non-rolling source that previously reported it completed successfully. Failed, partial or skipped feeds prevent closure.
  - Rolling-window sources (`jobright`, which only exposes the newest ~100 rows) never auto-close a posting on their own when rows age off the window; mixed rows (`jobright; simplify`) follow their other live full-list feeds.
  - Old direct-board `ats:` rows retain provenance. A row without an active feed stays saved until reviewed or rediscovered.
  - A scan re-judges every `new` row it did not return by today's title rules: rows the rules now reject (civil or power engineering, returning interns only, ...) are dropped and counted as `dropped` in the run's changes, the rest get their current `role_track` and `role_tier`, and broad titles go back to Decision-1. `applied`, `skipped` and `closed` rows are never moved or dropped.
  - Decision-1 settles broad titles ("Engineering Intern") once per company and role wording, so HNTB and Stripe get separate answers while season and year wording never splits one (`role_decisions.json`, keyed `company|role words`).

### B. `outreach.csv`
```text
id,company,website,city,location_rank,stage_or_batch,team_size,signal,signal_date,signal_score,source,yc_slug,contact_name,contact_title,email,email_confidence,linkedin,x,brief_path,status,sent_date,follow_up_date,notes
```
- **`signal_score`:** Deterministic score combining funding/launch recency + round fit (Seed $1.5M–$8M and Series A $8M–$25M in last 90 days score highest, then recent `Launch HN`, then recent YC batches <=50 people, then Series B).
- **`status`:** `new`, `go`, `skip`, `drafted`, `sent`, `followed_up`, `replied`. (Sticky once changed from `new`.)

### C. `applications.csv`
```text
Company,Role,Location,Date Applied,Current Status,Last Update Date,Next Step / Deadline,Source(s),Job URL,Notes
```
- **Atomic writes:** Every CSV write writes to `<file>.tmp` in the same directory and atomically renames over the target so an interrupted run can never corrupt your files.

---

## 7. Key Pipeline Mechanics

### A. Filter, Sort & Dedupe (`postings.csv`)
1. **Normalize:** Canonicalize ATS URLs (strip tracking params like `utm_*`, `gh_src`; resolve `boards.greenhouse.io/{co}/jobs/{id}`), lowercase/strip `Inc./LLC` from company names, expand title aliases (`SWE` ↔ `Software Engineer`, `FDE` ↔ `Forward Deployed Engineer`).
2. **Filter:**
   - Must match intern/co-op signal (`intern`, `co-op`, or tagged internship by source) and pass undergrad/degree check (reject `PhD`, `Doctorate`, `Master's only`, `Research Scientist` unless undergrad SWE).
   - Must match included role keywords and NOT hit exclusion list (ML/Research, QA-only, IT support, hardware/ME/EE, non-engineering).
   - Must match `Summer 2027` / `Fall 2027`, or have no explicit season with `posted >= seasonless_min_posted`.
   - **US-only location filter (`[filters].us_only = true` by default):** drops postings whose locations are all clearly non-US (as well as non-US discovered startups and unreviewed `new` rows in the UI API, while preserving non-`new` history). Set `us_only = false` to keep international locations. Kept postings are ranked by location tier.
3. **Dedupe against `applications.csv`:**
   - Exact/normalized `(company, role)` match → auto-mark posting `applied` (excluded from `new` queue).
   - Same normalized `company`, different normalized `role`, token Jaccard similarity in ambiguous zone (`0.35..0.85`) → collect into a single batch and ask the headless AI runner (`ai.extract`) to return `[{pair_id, decision: "same_role" | "different_role", reason}]`.
4. **Sort:** `(max(posted, updated) DESC, role_tier ASC, location_rank ASC)`.

### B. Startup Discovery & YC Cross-Enrichment (`outreach.csv`)
1. **SEC EDGAR Form D:** Query `efts.sec.gov/LATEST/search-index?forms=D` over `sec_lookback_days`, fetch `primary_doc.xml` politely (with compliant SEC `User-Agent` and `<=5 req/s`), keep `Other Technology` / `Computers` / software-related filings with `totalOfferingAmount` inside `[sec_min_offering_usd, sec_max_offering_usd]`, extract company, city/state, amount, date, and `relatedPersonsList` (executive officers/founders).
2. **Funding RSS:** Fetch all 4 verified active RSS XML feeds, keep items published within lookback window whose title/description hits funding signals (`raises`, `raised`, `seed`, `series a`, `series b`, `funding`, `$`), batch matching blurbs/articles into one `ai.extract` call returning strict JSON records **including any named founders/CEO/CTO mentioned in the funding news**.
3. **YC Directory (`yc-oss`) + `data-page` JSON & VC Portfolio Metadata:** Load cached `all.json` and build an in-memory lookup index by normalized company name & domain; also retain company metadata (`companyDomain`, `companyStaffCount`, descriptions, social links) already returned by Getro/Consider VC portfolio boards so non-YC VC-backed startups get rich profiles too.
   - Emit recent YC batches (`>= yc_min_batch_year`, `team_size` in `min_team_size..=max_team_size`, i.e. `10..=150`) as leads.
   - **Cross-enrichment:** For *any* startup discovered from SEC Form D, RSS, HN, or VC boards that matches the YC index, automatically fetch its unauthenticated `ycombinator.com/companies/{slug}` and `workatastartup.com/companies/{slug}` `data-page` JSON to attach founder names, bios, LinkedIn, X, tech stack, and check if it has open intern jobs (routing intern jobs to `postings.csv`!).
4. **Non-YC Company & Contact Enrichment (`enrich` on `go` rows):** Non-YC startups go through a 5-step waterfall so they get the same quality of contact + context data as YC startups:
   1. **Already-captured people:** Names already extracted from SEC Form D `relatedPersonsList`, Funding RSS articles, or HN `Launch HN`/`Who is Hiring` authors.
   2. **Company website crawl (`site_crawler.rs`):** Politely fetch homepage + `/about`, `/team`, `/company`, `/careers` → extract founder/CTO/eng-lead names, LinkedIn/X links, GitHub org URL, and product details (regex for links + headless `ai.extract` when team page prose needs parsing).
   3. **GitHub Org & Commit lookup (`github_email.rs`):** Using the GitHub org found on their site (or slug probe), query public org members + top repo commit authors/patches (free GitHub API) for technical founders' names, bios, X handles, and emails.
   4. **Hunter (`hunter.rs`):** If we have a name + domain, guess `first@`/`first.last@`/`flast@` and verify; if we still lack a name, run Hunter Domain Search on the company domain.
   5. **Apollo People Search (`apollo.rs`):** Given `company_domain` + target titles (`Co-Founder`, `CTO`, `VP Engineering`, `Head of Engineering`, `Engineering Manager`), returns name, title, LinkedIn URL, and verified work email for *any* startup regardless of VC backing.
5. **HN Algolia:** Pull recent `Launch HN` stories (and optional `Show HN`) + latest monthly `Who is Hiring` thread comments. Pre-filter `Who is Hiring` comments in Rust, then extract structured records via one batched `ai.extract` call.

### C. Headless AI (`src/ai/`)

Rust assembles the prompt, starts a subprocess in a fresh empty directory and validates its answer. Each call has a timeout. Claude and Codex receive input on stdin. Pi, AGY, Grok and Cursor receive prompt arguments, subject to the system argument length limit. Claude and Pi disable tools. Codex disables shell, plugins, web search and delegation. Grok requests an empty tool list. AGY and Cursor use their sandbox settings. Cursor uses read-only Ask mode. Provider settings and available tools vary, so the working directory alone cannot guarantee isolation.

The executable mapping and defaults are in the [README](README.md#ai-settings). `[ai.extract]` and `[ai.brief]` accept independent harness, model and effort values. A harness switch clears inherited model and effort. `ai --save` edits those keys in the selected TOML file and verifies the result before atomic replacement.

**JSON Reliability:** Extraction and dedupe prompts demand raw JSON matching a strict Rust `serde` struct. On parse failure, the runner retries once with the parse error appended; if it still fails, the error is logged loudly to `health` rather than silently dropping items.

---

## 8. Failure Reporting, Logging & Drift Detection (`src/health.rs`)

The dashboard and CLI report source outcomes separately.
1. **Per-source `SourceResult`:** Every fetcher returns `{ source_name, status: Ok | Partial | Failed, http_status, fetched_count, kept_count, duration_ms, warnings: Vec<String>, error: Option<String> }`.
2. **Schema & 0-Result Drift Detection:**
   - Compare `fetched_count` against `baselines.json` (last healthy count for that source).
   - If a previously healthy source returns `0` items or drops >80% unexpectedly, emit a loud **`DRIFT WARNING`** even on HTTP `200 OK`.
   - If a parser fails to find an expected field (e.g. `__NEXT_DATA__`, `window.serverInitialData.csrfToken`, or Simplify's `terms`), emit a **`SCHEMA WARNING`** with the exact missing key/selector.
3. **Terminal Output:** Every `scan` / `discover` / `run` ends with a concise health table showing green `OK`, yellow `WARN (drift/partial)`, or red `FAIL (error + hint)`.
4. **Persistent Logs:** Appends the full `RunReport` JSON line to `~/.local/state/job-hunt/logs/runs.jsonl` (rotated to last 100 runs) and surfaces any errors/warnings in a banner at the top of the local browser UI.

---

## 9. Local Browser UI (`src/web/`)

Embedded single-file HTML/CSS/JS served by `axum` on `http://127.0.0.1:7474` (binds localhost only):
- **REST API:**
  - `GET /api/postings`, `PATCH /api/postings/:id` (update status/notes → writes `postings.csv`; flipping status to `applied` also appends the role to `applications.csv`; when `[filters].us_only = true`, `GET /api/postings` omits unreviewed `new` non-US rows while preserving reviewed history)
  - `GET /api/outreach`, `PATCH /api/outreach/:id` (update status/notes → writes `outreach.csv`; respects `[filters].us_only` for `new` rows)
  - `POST /api/outreach/:id/enrich`, `POST /api/outreach/:id/brief` (individual actions or `approved_only` to recheck eligibility for each bulk action)
  - `GET /api/briefs/:slug`, `PUT /api/briefs/:slug` (read/edit `outreach/<slug>.md`)
  - `GET /api/applications`, `PATCH /api/applications/:id` (update status/notes), `POST /api/import-simplify` (one-click import newest Simplify CSV or uploaded file into `applications.csv`)
  - `GET /api/health` (reads recent `runs.jsonl` for the Health/Errors banner)
- **Session-only Postings hide:** The Postings tab includes a **Hide** action per row (plus a toolbar **Show N hidden** restore button) backed strictly by an in-memory browser `Set` — it never writes to `postings.csv` and resets on page reload.
- **Zero lock-in:** Every persistent action writes directly back to the CSV/Markdown files on disk.

---

## 10. Verification

See the [developer commands](README.md#updates-and-development) for offline tests and optional live checks. The Python tests cover installation, link conflicts and reporting from a partially populated tracker.

1. **Unit Tests (`cargo test --lib`):**
   - Role/degree/season/location filters (SWE, Full Stack, FDE, AI Eng, Data Eng, ML exclusion, PhD exclusion, Spring 2027 exclusion, seasonless `N/A` cutoff, `us_only` location filtering and international toggle).
   - Exact 3-level sort (`date DESC → role_tier ASC → location_rank ASC`).
   - Company/title/URL normalization and alias expansion (`SWE` ↔ `Software Engineer`).
   - Status preservation (`applied`/`skipped` sticky; vanished → `closed`; errored or rolling-window sources like `jobright` never auto-close rows on their own; unreviewed rows the scan did not return are re-tracked or dropped by the current rules).
   - Drift detector (triggers warning on sudden 0-count or >80% drop).
2. **Recorded Fixture Parser Tests (`tests/fixtures/`):**
   - Real saved snapshots of Simplify JSON, ApplyGuy JSON, vanshb03 JSON, speedyapply MD, Jobright MD, Greenhouse/Lever/Ashby/Workday/SmartRecruiters/Rippling/Gem JSON, Getro `__NEXT_DATA__`, Consider response JSON, YC/WaaS `data-page`, SEC Form D XML, RSS XML, HN Algolia JSON, and Simplify tracked-jobs CSV.
   - Verify Simplify CSV import idempotency (running twice adds 0 duplicates).
3. **Startup Discovery Precision/Recall Evaluation (`tests/eval/`):**
   - Curated labeled sample of 52 real RSS items and 37 SEC Form D filings (tagged `true_target` vs `noise` like VC funds/real estate/biotech/Series E).
   - Run the deterministic keyword/industry pre-filter + LLM extraction against the labeled set and print exact **precision, recall, false negatives, and false positives** so filters/prompts can be tuned objectively before shipping.
4. **Live Smoke & UI Round-Trip Tests:**
   - Live smoke check against each public source (verifying 0 unhandled panics and clean health summary).
   - Exercise all six adapters with local test executables. Run `job-hunt ai --check` for a live provider test using synthetic inputs.
   - Axum test client (`tower::ServiceExt`) verifying UI API read/write round-trips preserve CSV quoting and Markdown contents cleanly.

---

## 11. Post-v1 Extension Seams (Not Built in v1)

- **VPS Cron + Discord Webhook (v1.5):** Add `src/notify/discord.rs` + `job-hunt scan --notify-discord` using `DISCORD_WEBHOOK_URL` and diffing newly added `id`s against the previous run. Deployment would also require the relevant AI CLI, browser dependencies and a way to keep the tracker in sync.
- **Automated Applying (v2+):** Separate browser/computer-use runner reading `status=new` rows from `postings.csv` and writing completed rows to `applications.csv`.

---

## 12. Verified Endpoint & Schema Reference (Tested Live 2026-12-09/10)

The active sources use these endpoints. Check `job-hunt health` for current responses.

### Postings Sources
- **Simplify Summer 2027:** `GET https://raw.githubusercontent.com/SimplifyJobs/Summer2027-Internships/dev/.github/scripts/listings.json` (~13 MB; branch is `dev`, `main` 404s). Fields: `id`, `company_name`, `title`, `locations[]`, `terms[]` (includes literal `"N/A"` for ~1,419 seasonless postings), `degrees[]` (`"Bachelor's"`, `"Master's"`, `"PhD"`), `category` (`"Software"`, `"AI/ML/Data"`, `"Hardware"`, `"Product"`, `"Quant"`), `date_posted` (unix sec), `date_updated` (unix sec), `active`, `is_visible`, `url` (direct ATS URL), `sponsorship`.
- **ApplyGuy 2027:** `GET https://raw.githubusercontent.com/ApplyGuy/2027-Internships/main/data/internships.json` (~208 KB). Root: `{ updatedAt, jobs[] }`; each job: `id`, `company`, `title`, `category`, `location`, `season`, `posted`, `listingUrl` (direct ATS URL).
- **vanshb03 Summer 2027:** `GET https://raw.githubusercontent.com/vanshb03/Summer2027-Internships/dev/.github/scripts/listings.json` (~2.5 MB; same schema as Simplify).
- **speedyapply 2027 SWE:** `GET https://raw.githubusercontent.com/speedyapply/2027-SWE-College-Jobs/main/README.md` (Markdown table).
- **Jobright 2026 SWE:** `GET https://raw.githubusercontent.com/jobright-ai/2026-Software-Engineer-Internship/master/README.md` (Markdown table; branch is `master`). Columns: company, linked job title, location, work model, and a year-less date (`Dec 17`). `↳` repeats the company above. The page promises 7 days but held only the newest 100 rows (1 to 3 days) in December 2026, so `merge.rs` treats `jobright` as a rolling-window source and never auto-closes rows solely for aging off the table. Links are `jobright.ai/jobs/info/{id}` pages, so an employer URL from another source wins when rows merge.
- **Getro** reads `props.pageProps.network.id` from the board HTML. It posts the configured search query to `https://api.getro.com/api/v2/collections/{id}/search/jobs` in zero-based pages of 50. For duplicate IDs at page boundaries, it requests an overlapping page of a different size and adds only unseen IDs. An unresolved count discrepancy produces a partial result. A search failure falls back to partial HTML results when available.
- **Consider** uses a board-specific session from `GET {host}/jobs`, then `POST {host}/api-boards/search-jobs`. It sets `query.titlePrefix` to `intern`, requests ungrouped jobs and follows `meta.sequence` while the total exceeds the count received.
- **Greylock** follows numbered pages and reads the last rendered job list to avoid the repeated first-page placeholder. **a16z** loads additional cards with an embedded Python helper using local Chromium and cached Playwright through `uv`. The browser uses a temporary profile. The Rust parser checks the number of distinct listings against the displayed total.

### Startup Discovery & Enrichment Sources
- **SEC EDGAR Form D:**
  - Search: `GET https://efts.sec.gov/LATEST/search-index?forms=D&dateRange=custom&startdt=YYYY-MM-DD&enddt=YYYY-MM-DD` (requires descriptive `User-Agent` header; throttle `<= 5 req/s`).
  - Filing XML: from hit `_id` (`{acc_no}:{filename}`), CIK integer = `int(acc_no.split('-')[0])`, fetch `https://www.sec.gov/Archives/edgar/data/{cik}/{acc_no_nodashes}/primary_doc.xml` → `primaryIssuer/entityName`, `issuerAddress/city`, `issuerAddress/stateOrCountry`, `industryGroup/industryGroupType`, `offeringSalesAmounts/totalOfferingAmount`, `relatedPersonsList/relatedPersonInfo` (`firstName`, `lastName`, `relationship`).
- **Funding News RSS (XML):**
  - `https://techcrunch.com/category/venture/feed/`
  - `https://news.crunchbase.com/feed/`
  - `https://www.alleywatch.com/feed/`
  - `https://siliconangle.com/category/emerging-tech/feed/`
- **YC Directory & Company Pages:**
  - Snapshot: `GET https://yc-oss.github.io/api/companies/all.json` (~11 MB).
  - Unauthenticated enrichment: `GET https://www.ycombinator.com/companies/{slug}` and `GET https://www.workatastartup.com/companies/{slug}` → HTML-unescape `data-page="..."` JSON → `props.company.founders[]` (`full_name`/`name`, `title`, `founder_bio`/`bio`, `linkedin_url`/`linkedin`, `twitter_url`), `props.company.jobs[]`.
- **Hacker News (Algolia API):**
  - Launch HN: `GET https://hn.algolia.com/api/v1/search_by_date?query=%22Launch+HN%22&tags=story`
  - Show HN: `GET https://hn.algolia.com/api/v1/search_by_date?tags=show_hn`
  - Who is Hiring: `GET https://hn.algolia.com/api/v1/search_by_date?tags=story,author_whoishiring` → latest `objectID` → `GET https://hn.algolia.com/api/v1/search_by_date?tags=comment,story_{id}`.

### Simplify CSV import schema
- **Input headers:** `Job Title,Company Name,Location,Job URL,Applied Date,Status,Status Date,Archived,Date Archived,Notes,job_type`
- **Output (`applications.csv`) headers:** `Company,Role,Location,Date Applied,Current Status,Last Update Date,Next Step / Deadline,Source(s),Job URL,Notes`
- **Mapping:** `Company Name` → `Company`, `Job Title` → `Role`, `Location` → `Location`, `Applied Date` → `Date Applied`, title-cased `Status` (`APPLIED` → `Applied`) → `Current Status`, `Status Date` → `Last Update Date`, `""` → `Next Step / Deadline`, `"Simplify"` → `Source(s)`, `Job URL` → `Job URL`, `Notes` → `Notes`.
