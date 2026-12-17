# Job Hunt Pipeline — PRD

**Product requirements for v1** · [Getting started](README.md) · [Architecture](ARCHITECTURE.md)
**Last updated:** 2026-12-14
**Language:** Rust

## 1. What We're Building (Plain English)

A local, on-demand Rust CLI + lightweight local browser UI that automates finding two kinds of Summer/Fall 2027 SWE internship opportunities:

1. **Apply-Now Postings (`postings.csv`)** — Companies that already posted an intern role. Pulls from public 2027 GitHub trackers and VC portfolio job boards; marks roles matched to `applications.csv`; filters out non-SWE/PhD roles; and sorts **newest first → best role fit → preferred location**.
2. **Startup Cold Outreach (`outreach.csv` + `outreach/<company>.md`)** — Early-stage startups that likely don't have an intern posting yet (recently funded via SEC Form D or funding RSS, recent YC batches, HN Launch HN / Who is Hiring). Ranks the hottest leads at the top, enriches them (including cross-referencing YC data), finds founder/engineering lead contacts (email + LinkedIn), and generates a structured research brief + starting-point cold email connecting their product to your background.

**Scope of v1:** Runs locally, on demand, backed by plain files on disk so both the local web UI and coding agents can read/edit everything directly.

**Planned Future Improvements (Post-v1):**
1. **VPS Cron + Discord Webhook Alerts** *(first planned addition after v1 works locally)* — Run the postings scanner hourly on a VPS and send a Discord notification the moment a new matching posting opens.
2. **Automated Applying (Computer/Browser Use)** — Later exploration for auto-applying to postings via a browser/computer-use workflow.

---

## 2. Hard Rules & Non-Goals (v1)

- **Never** send emails or submit applications automatically. You always review, tweak, apply, and send.
- **`applications.csv` is sacred** — only real applications you've submitted go in it. Found leads never go into `applications.csv`.
- **Simplify integration:** Assumes the user may use Simplify's Chrome extension for autofill and periodically export their Simplify Job Tracker CSV to `downloads_dir`; `job-hunt import` syncs newly submitted applications cleanly into `applications.csv`.
- **No scraping login-walled or anti-bot sites in v1** (LinkedIn, Wellfound, Built In, the Jobright web app, Intern List, App Expo). Those stay manual for now (Jobright's public GitHub internship README table is scanned).
- **Limit AI access.** Rust fetches inputs and writes tracker files. Use headless prompts with each CLI’s tool restrictions or sandbox settings. The selected provider receives the supplied prompt. See the [execution details](ARCHITECTURE.md#c-headless-ai-srcai).
- **Portability** — The [installation guide](README.md#install) covers configurable paths, dependencies and the optional shared agent skill.

---

## 3. Data Layout (On Disk)

The [example configuration](config.example.toml) stores files under `~/job-hunt-data`. You can set `[paths].data_dir` to any local folder.

- `applications.csv` contains recorded submissions and is created on demand.
- `postings.csv` *(generated/updated)* — Open roles to apply to.
- `outreach.csv` *(generated/updated)* — Startups without a posting to cold-outreach.
- `outreach/<company-slug>.md` *(generated)* — Research brief + dot-connections + draft starting-point message, linked from `outreach.csv`.
- `profile.md` *(candidate profile)* — Education, work experience, projects, tech stack, and links used to connect dots between the candidate and each startup.

---

## 4. Filtering, Ranking & Deduplication

### `postings.csv` Filtering (What gets kept vs. dropped)
- **Role / Track (filter):**
  - **Keep:** Software Engineer (SWE), Full Stack, Forward Deployed Engineer (FDE), Frontend, Backend, AI Engineer, Mobile, Infra/Platform, SRE/DevOps, Security, Data Engineering.
  - **Drop:** Machine Learning / Research Scientist, QA-only, IT support, hardware, mechanical, electrical, non-engineering.
- **Level / Degree (filter):**
  - **Keep:** Intern / Internship / Co-op (undergrad/bachelor's or unspecified).
  - **Drop:** Full-time / senior roles, PhD-only or Master's-only roles (checked via title + Simplify's `degrees` field).
- **Season (filter):**
  - **Keep:** Summer 2027, Fall 2027, co-ops in that window, **and** postings with no stated season (`N/A` / rolling) if posted recently (e.g. Aug 2026+) — flagged as `season=unspecified`.
  - **Drop:** Spring 2027 or earlier (e.g. Winter/Spring 2026–2027, Summer 2026).
- **Location (filter + rank):** Defaults to **US-only (`[filters].us_only = true`)**, dropping clearly non-US postings and discovered startups (and hiding unreviewed `new` non-US rows in the UI API while preserving reviewed history). Set `us_only = false` to include international locations. Kept postings are ranked by location priority tier below.

### `postings.csv` Sorting (Exact 3-Level Sort)
1. **Date posted / updated** — newest first.
2. **Role priority tier:**
   1. Software Engineer Intern
   2. Full Stack Engineer Intern
   3. Forward Deployed Engineer Intern
   4. Other included roles (Frontend, Backend, AI Engineer, Mobile, Infra/Platform, SRE/DevOps, Security)
   5. Data Engineering Intern
3. **Location priority tier:**
   1. Remote
   2. SF / Bay Area
   3. St. Louis
   4. Chicago
   5. NYC
   6. Anywhere else

*(Status preservation: rows marked `applied` or `skipped` keep their status permanently; roles that vanish from all of their active non-rolling sources get marked `closed`, while rolling-window feeds like `jobright` never auto-close rows on their own.)*

### `outreach.csv` Ranking
Sorted by **signal strength & freshness** (highest likelihood of taking a paid SWE intern):
1. **Signal recency & type:** Just raised Seed ($1.5M–$8M) or Series A ($8M–$25M) in the last 1–90 days (SEC Form D or Funding RSS) or recent `Launch HN` → highest priority; recent YC batches (last ~2 years) and early Series B next; general leads below. Team size filter for cold outreach: **10–150 employees** (configurable in `config.toml`), plus `[filters].us_only = true` by default to focus on US startups.
2. **Location priority tier:** same order (Remote → SF/Bay Area → St. Louis → Chicago → NYC → Anywhere else).

### Deduplication (By Role, Not Company)
Applying to the same company for a *different* role is allowed.
1. **Across sources:** Match on canonical ATS URL / job ID when available; otherwise normalized `company + title + location`.
2. **Against `applications.csv`:** Deterministic normalization first (lowercase, strip punctuation/Inc/LLC, strip season/year boilerplate, expand aliases like `SWE` ↔ `Software Engineer`).
3. **LLM tie-breaker:** For the small number of fuzzy same-company pairs where normalized titles are close but not identical, run a **single batched headless LLM call** returning `same_role` or `different_role`.

---

## 5. Verified Data Sources

All endpoints below were verified live (`200 OK`, no login required) on 2026-12-09/10.

### A. Job Postings (Apply-Now Track)

| Source | How It's Pulled | Notes |
|---|---|---|
| **Simplify Summer 2027** | Raw GitHub JSON (`SimplifyJobs/Summer2027-Internships`, `dev` branch `listings.json`) | ~5,000 active listings; direct ATS URLs, `terms`, `degrees`, timestamps. |
| **ApplyGuy 2027** | Raw GitHub JSON (`ApplyGuy/2027-Internships`, `data/internships.json`) | Updated daily; direct `listingUrl`. |
| **vanshb03 Summer 2027** | Raw GitHub JSON (`vanshb03/Summer2027-Internships`, `dev` `listings.json`) | Community-curated additions in Simplify schema. |
| **speedyapply 2027 SWE** | Raw GitHub Markdown (`speedyapply/2027-SWE-College-Jobs`, `README.md`) | Daily-updated SWE intern table. |
| **Jobright 2026 SWE** | Raw GitHub Markdown (`jobright-ai/2026-Software-Engineer-Internship`, `master` branch `README.md`) | Rolling table of the newest 100 SWE intern roles with work model; links go to Jobright job pages; rolling-window rows are not auto-closed when they age off the table. |
| **VC Boards — Getro** | Public HTML with embedded `__NEXT_DATA__` JSON on `/jobs?q=intern`: **Accel**, **General Catalyst**, **Khosla**, **Techstars** (extensible to any Getro VC board) | The HTML supplies the collection ID. The public job search provides the remaining pages. |
| **VC Boards — Consider** | Standard 2-step HTTP session (GET `/jobs` for session cookie + `window.serverInitialData.csrfToken`, then POST `/api-boards/search-jobs`): **Sequoia**, **Bessemer** (extensible to any Consider VC board) | Verified `200 OK` on Sequoia (11,378 jobs); includes `companyDomain`, `companyStaffCount`, and direct ATS URLs. |
| **VC Boards — SSR HTML** | Public job listings on **a16z** and **Greylock** | Follow numbered links on Greylock and the browser button on a16z. |

### B. Startups & Cold Outreach Track

| Source | How It's Pulled | Role in Pipeline |
|---|---|---|
| **SEC EDGAR Form D** | Official free US Gov API (`efts.sec.gov` + `primary_doc.xml`) | Catches newly funded US startups (Seed / Series A / SAFE Reg D filings) within ~15 days — often before press. Gives company, city, tech industry, exact `$` raised, and **founder/executive names**. |
| **Funding News RSS Feeds** | Free public XML feeds: **TechCrunch Venture**, **Crunchbase News**, **AlleyWatch**, **SiliconANGLE** | Pure Rust fetches XML & keyword-filters for Seed/Series A raises; one batched LLM call extracts structured startup JSON. |
| **YC Directory (`yc-oss`) + YC / WaaS Company Pages** | `yc-oss.github.io/api/companies/all.json` + unauthenticated `data-page` JSON on `ycombinator.com/companies/{slug}` and `workatastartup.com/companies/{slug}` | **Dual role:** (1) Lead source for recent YC startups (10–150 employees); (2) **Enrichment lookup** for *any* YC-backed startup found anywhere else — yields founder names, bios, LinkedIn, X, stack, and open jobs. |
| **HN `Launch HN`, `Show HN`, & `Who is Hiring`** | Official free Algolia JSON API (`hn.algolia.com/api/v1/search_by_date`) | `Launch HN` surfaces brand-new YC launches with rich founder writeups; monthly `Who is Hiring` comments are pre-filtered in Rust and extracted by a batched LLM pass. |

### C. Excluded in v1 (Manual Only)
LinkedIn, Wellfound, Built In, the Jobright web app (its public GitHub README table is scanned), Intern List, App Expo (`empluzzed.fyi`). Candidate for future browser-use workflow.

---

## 6. Contact Finding, Outreach Briefs & AI Execution

### Contact & Company Enrichment Waterfall (Works for Both YC and Non-YC Startups)
Discovery may already supply contact details. Bulk contact lookup processes `go` rows with missing information.
Target: **Founder / CTO** (10–25 employees) or **VP/Head of Eng / Eng Manager** (25–150 employees) — aiming for **email + LinkedIn** (plus X when available).

1. **Free structured company & people enrichment (all startups, YC and non-YC):**
   - **Funding RSS article text:** Extract named founders/CEO/CTO directly from TechCrunch / Crunchbase / AlleyWatch / SiliconANGLE funding articles during `discover`.
   - **SEC EDGAR Form D:** Pull executive officers & founders directly from `relatedPersonsList` in `primary_doc.xml` (works for *any* funded US startup, even stealth non-YC companies).
   - **Company website crawl:** Fetch homepage + `/about`, `/team`, `/company`, `/careers`, `/blog` to extract product context, founder/eng-lead names, social links (LinkedIn, X), and their GitHub org link.
   - **VC portfolio metadata (Getro / Consider):** Retain company descriptions, staff count, stage, domain, and social links already embedded in VC portfolio board responses (covers Sequoia, Bessemer, Accel, General Catalyst, Khosla, Techstars, etc.).
   - **YC / WaaS `data-page` JSON:** Cross-referenced whenever a startup is YC-backed (adds founder bios, LinkedIn, X, tech stack, and open jobs).
   - **GitHub Organization lookup (free):** Query `api.github.com/orgs/{org}` + public members & top repo commit authors (`.patch`) — great for finding CTOs/founding engineers and real emails at non-YC dev/AI startups.
2. **Free-tier contact fallbacks (only for `go` rows still missing email or LinkedIn):**
   - **Pattern guess + Hunter verify:** Guess `first@`, `first.last@`, `flast@` and verify via Hunter free tier (or Hunter Domain Search when no name was found yet).
   - **Apollo People Search (free tier):** Given `company_domain` + target titles (`Co-Founder`, `CTO`, `VP Engineering`, `Head of Engineering`, `Engineering Manager`), returns name, title, LinkedIn URL, and verified work email for *any* startup (YC or non-YC).

### Outreach Brief (`outreach/<company-slug>.md`)
Focused on **research + dot-connecting + a solid starting draft** (no voice-cloning needed):
- What the company builds, stage/funding signal, and why they're interesting.
- Who you're reaching out to (role, background, LinkedIn/X/email).
- **Dot-connections:** Specific links between their product/tech stack and your projects, stack, and experience from `profile.md`.
- 2–3 concrete hook options + a short (4–5 sentence) starting-point cold email and 1 follow-up.

### Headless AI and user approval

`populate` refreshes both lists for review. `prepare` runs contact enrichment and drafts only missing briefs for approved `go` rows. The dashboard offers the same action. A named command or a single row action can directly select a company. Credit-based lookups still require `go`. `run` combines collection and preparation before the UI opens.

The supported CLIs are Claude Code, Codex, Antigravity, Pi, Grok and Cursor. They process supplied text and return JSON or Markdown. Rust writes the tracker files. The CLI accepts temporary overrides and stores independent settings for extraction and briefs on explicit request. See [AI settings](README.md#ai-settings).

---

## 7. Simplify CSV Import

Verified against Simplify's tracked-jobs CSV export format (`Simplify_Tracked_Jobs_YYYY-MM-DD.csv`):
- **Simplify columns:** `Job Title, Company Name, Location, Job URL, Applied Date, Status, Status Date, Archived, Date Archived, Notes, job_type`
- `job-hunt import [path]` (defaults to newest `Simplify_Tracked_Jobs_*.csv` in `~/Downloads`) appends new applications into `applications.csv`, skips duplicates, and marks matching `postings.csv` rows as `applied`.

---

## 8. Local Browser UI

A lightweight localhost web server built into the Rust binary (`job-hunt ui`) reading/writing the CSV and Markdown files on disk directly:
- **Postings tab:** Filter/search, sorted by date → role → location, one-click apply link, session-only **Hide** (plus **Show N hidden** restore, strictly in browser memory without editing CSVs), and persistent status flips (`applied` / `skip`).
- **Outreach tab:** Sorted by signal → location, flip status (`go` / `skip` / `sent` / `replied`), trigger contact lookup & brief generation, view/edit `outreach/<company-slug>.md`.
- **Applications tab:** View `applications.csv` + one-click Simplify CSV import (a button that reads the newest `Simplify_Tracked_Jobs_*.csv` from `~/Downloads` — or lets you pick/drop a file — and merges new rows into `applications.csv`).
- **Run Health / Logs banner:** Surfaces any source failures, HTTP errors, parse errors, or sudden 0-result warnings from the most recent run so broken sources never go unnoticed.

---

## 9. Failure Reporting, Logging & Drift Detection

Because external sites and unofficial JSON endpoints can change without notice, **nothing may fail silently**:
- **Per-run console summary:** Every run prints a per-source breakdown (fetched count, new items, errors, HTTP status codes, parse failures).
- **Zero-result / schema drift warnings:** If a previously working source suddenly returns 0 jobs or unexpected JSON/HTML structure, flag it loudly as a warning even if the HTTP request returned `200 OK`.
- **Persistent run logs:** Append structured run logs to disk (e.g. local `logs/runs.jsonl` or dated log files) with timestamps, source name, error message, and counts — readable from both the CLI and the local browser UI.
- **Graceful isolation:** One failing source logs an error and raises a warning, while all healthy sources still complete normally.

---

## 10. Success criteria and verification

The verification plan covers these areas.

1. **Posting filters & 3-level sort:** Unit tests over curated edge cases (SWE vs ML vs AI Eng vs FDE vs PhD-only vs Spring 2027 vs seasonless `N/A` vs US/non-US locations) confirm default US-only filtering, the `us_only = false` toggle, correct role/degree/season filtering, and exact `date → role_tier → location_tier` ordering.
2. **Role-level deduplication:** Check representative application records and synthetic pairs (exact ATS URL match, alias normalization `SWE` ↔ `Software Engineer`, same-company different-role kept, fuzzy same-role caught by LLM tie-breaker).
3. **Funding RSS + SEC Form D precision/recall:** Evaluated against a saved sample of real RSS feeds and Form D filings to measure **false negatives** (missed Seed/Series A tech startups) and **false positives** (non-tech funds, real estate, late-stage mega-rounds) so keyword filters and LLM prompts can be tuned objectively.
4. **Source parser resilience:** Fixture-based tests for Simplify, ApplyGuy, vanshb03, speedyapply, Jobright, Greenhouse, Lever, Ashby, Workday, SmartRecruiters, Rippling, Gem, Getro (`__NEXT_DATA__`), Consider (2-step CSRF), YC/WaaS (`data-page`), SEC Form D XML, RSS XML, and HN Algolia JSON — plus graceful partial-failure handling (one broken source never crashes a run).
5. **Simplify CSV import idempotency:** Importing the same Simplify export twice adds 0 duplicate rows and preserves existing `applications.csv` notes/statuses.
6. **AI execution and brief quality** — Check all adapters with synthetic data. Verify that saved defaults and one-off flags select the expected model, effort and harness. Review briefs for grounded claims and preserve hand edits.
7. **Local UI round-trip:** Status changes in the browser persist cleanly to CSV/MD on disk without corrupting formatting or quoting, and survive reload.
8. **Portability & `README.md`:** Documented setup for external users (configurable paths, required/optional CLI harnesses on `PATH`, auth setup, optional templates and profile setup for drafts).
