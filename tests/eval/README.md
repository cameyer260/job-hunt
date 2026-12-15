# Startup-discovery precision/recall evaluation (ARCHITECTURE.md §10, Layer 3)

Labeled samples of **real** items, collected live on 2026-12-10, used by `tests/eval_discovery.rs`.

```sh
cargo test --locked --test eval_discovery -- --nocapture  # deterministic filters
cargo test --locked --test eval_discovery -- --ignored --nocapture  # live Claude evaluations
```

## Datasets

| File | Items | true_target | noise | Source |
|---|---|---|---|---|
| `rss_labeled.json` | 52 | 14 | 38 | TechCrunch Venture, Crunchbase News, AlleyWatch, SiliconANGLE (page 1, plus `?paged=2/3` of the same feeds: page 1 alone held only ~10 early-stage raises) |
| `sec_form_d_labeled.json` | 37 | 15 | 22 | EDGAR EFTS `forms=D`, filed 2026-11-10..2026-12-10, verbatim `primary_doc.xml` |

RSS `title`/`description` are exactly what `funding_rss::parse_rss_xml` produced from the live XML (HTML stripped, 600-char cap), so the eval sees what production sees. Form D `xml` is the verbatim filing; the eval re-parses it with `sec_form_d::parse_form_d_xml`. Each item has a `label_confidence` (`high` or `medium`) so borderline labels can be told apart from clear-cut ones.

## Labeling rubric

**true_target**: a realistic cold-outreach target for a SWE intern. That means an operating software / AI / devtool / SaaS / fintech-software / healthtech-software startup, or a robotics/autonomy/AI-device startup whose core product is software, raising pre-seed through early Series B, at no more than about $50M (Form D: offering in `$1.5M..=$50M`).

**noise**:
- VC funds, SPVs, and "a Series of ..." vehicles
- real estate
- biotech, pharma, and therapeutics
- Series C+ rounds, or any round over about $50M (mega-seeds and mega-Series A included)
- acquisitions, IPOs, and secondaries
- roundups, events, opinion pieces, and product launches with no raise
- hardware-only component, material, or satellite makers
- media/content companies
- Form D: offerings outside `$1.5M..=$50M`, and established (non-startup) issuers

Form D has no business description, so its labels come from the filing itself: industry group, entity type, `yearOfInc`, security types, investor count, and offering size. Where the issuer's business is publicly known, that was used too. Rows that couldn't be labeled confidently were left out.

## Last measured results (2026-12-13)

| Stage | True positives | False positives | True negatives | Missed targets | Precision | Recall | F1 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RSS rules | 14 | 7 | 31 | 0 | 0.667 | 1.000 | 0.800 |
| RSS with extraction | 14 | 0 | 38 | 0 | 1.000 | 1.000 | 1.000 |
| SEC Form D rules | 12 | 0 | 22 | 3 | 1.000 | 0.800 | 0.889 |
| SEC Form D with triage | 15 | 0 | 22 | 0 | 1.000 | 1.000 | 1.000 |

The live tests in [eval_discovery.rs](../eval_discovery.rs) call Claude Sonnet 5.5 at medium effort and consume provider quota. They use the harness and model specified in the tests regardless of your local tracker defaults.

An earlier run accepted a satellite network operator. After the extraction prompt clarified the difference between network infrastructure and a software product, the rerun classified all 52 news examples correctly. These small datasets were also used for tuning. Scores can vary on repeated calls and on new data.

## Refreshing the data

Collect another sample from the same feeds and EDGAR queries, keep the parsed fields and apply the rubric above. Use your own SEC contact information. Keep credentials and personal tracker data out of fixtures. Related persons inside Form D XML are public SEC data about issuers’ officers.
