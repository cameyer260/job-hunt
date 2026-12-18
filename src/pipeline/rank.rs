//! Exact 3-level postings sort and outreach signal scoring/ranking.

use crate::models::{OutreachLead, Posting, RawStartupLead};
use chrono::NaiveDate;
use regex::Regex;
use std::cmp::{Ordering, Reverse};
use std::sync::LazyLock;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex must compile")
}

// ---------------------------------------------------------------------------
// Location rank
// ---------------------------------------------------------------------------

static REMOTE_LOC: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(remote|work from home|wfh|anywhere|distributed)\b"));
static NEGATED_REMOTE_LOC: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(not(\s+a)?|no|non)[- ]?(remote|work[- ]from[- ]home|wfh)\b")
});
static BAY_AREA: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(san francisco|sf|bay area|silicon valley|palo alto|mountain view|menlo park|sunnyvale|santa clara|san jose|san josé|cupertino|redwood city|san mateo|oakland|berkeley|fremont|burlingame|emeryville|milpitas|foster city|los gatos|san bruno)\b",
    )
});
static ST_LOUIS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(st\.? louis|saint louis|stl|edwardsville|creve coeur|(clayton|chesterfield|o'fallon|maryland heights|kirkwood|brentwood|webster groves), (mo|missouri))\b",
    )
});
static CHICAGO: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(chicago|evanston|naperville|oak brook|schaumburg|deerfield, (il|illinois))\b")
});
static NYC: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(nyc|new york city|manhattan|brooklyn|queens|jersey city|hoboken|long island city)\b")
});

/// Same-named places outside the preferred metros.
const LOOKALIKES: &[&str] = &[
    "st. louis park",
    "st louis park",
    "saint louis park",
    "manhattan beach",
    "manhattan, ks",
    "manhattan, kansas",
    "san jose, costa rica",
    "san josé, costa rica",
];

/// "New York" as a city (`New York, NY`, `US-NY-New York`), not as the state in
/// `Rochester, New York`.
fn mentions_new_york_city(s: &str) -> bool {
    s.match_indices("new york")
        .any(|(i, _)| !s[..i].trim_end().ends_with(','))
}

fn single_location_rank(lowered: &str) -> u8 {
    let mut s = lowered.replace(['’', '‘'], "'");
    for lookalike in LOOKALIKES {
        s = s.replace(lookalike, " ");
    }
    let s_for_remote = NEGATED_REMOTE_LOC.replace_all(&s, " ");
    if REMOTE_LOC.is_match(&s_for_remote) {
        1
    } else if BAY_AREA.is_match(&s) {
        2
    } else if ST_LOUIS.is_match(&s) {
        3
    } else if CHICAGO.is_match(&s) {
        4
    } else if NYC.is_match(&s) || mentions_new_york_city(&s) {
        5
    } else {
        6
    }
}

/// `1` Remote, `2` SF/Bay Area, `3` St. Louis, `4` Chicago, `5` NYC, `6` anywhere else
/// (including international). Multi-location postings take the best (lowest) rank.
pub fn location_rank(locations: &str, remote: bool) -> u8 {
    if remote {
        return 1;
    }
    locations
        .to_lowercase()
        .split([';', '|', '\n'])
        .map(single_location_rank)
        .min()
        .unwrap_or(6)
}

// ---------------------------------------------------------------------------
// Postings sort
// ---------------------------------------------------------------------------

fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    let head = s.get(..10).unwrap_or(s);
    NaiveDate::parse_from_str(head, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%m/%d/%Y"))
        .ok()
}

fn latest_date(posted: &str, updated: &str) -> Option<NaiveDate> {
    parse_date(posted).max(parse_date(updated))
}

/// Exact 3-level sort:
/// 1. `max(posted, updated)` DESC (undated rows last)
/// 2. `role_tier` ASC
/// 3. `location_rank` ASC
///
/// then `company` (case-insensitive), `title`, `id` ascending as deterministic tie-breakers.
pub fn sort_postings(postings: &mut [Posting]) {
    postings.sort_by_cached_key(|p| {
        let date = latest_date(&p.posted, &p.updated);
        (
            date.is_none(),
            Reverse(date),
            p.role_tier,
            p.location_rank,
            p.company.to_lowercase(),
            p.title.to_lowercase(),
            p.id.clone(),
        )
    });
}

// ---------------------------------------------------------------------------
// Outreach signal score
// ---------------------------------------------------------------------------

const FRESH_WINDOW_DAYS: i64 = 90;

static FUNDING_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(pre-?seed|seed|series [a-f]|form d|sec|raised?|raises|raising|funding|funded|round|venture)\b",
    )
});
static SEED_A_STAGE: LazyLock<Regex> = LazyLock::new(|| re(r"\b(pre-?seed|seed|series a)\b"));
static SERIES_B_STAGE: LazyLock<Regex> = LazyLock::new(|| re(r"\bseries b\b"));
static LATE_STAGE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(series [c-f]|growth|late[- ]stage|ipo|pre-ipo)\b"));
static LAUNCH_HN: LazyLock<Regex> = LazyLock::new(|| re(r"\blaunch hn\b"));
static WHO_IS_HIRING: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(who is hiring|who's hiring|whoishiring)\b"));
static YC_SOURCE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(yc|y combinator|ycombinator|yc-oss|workatastartup|waas)\b"));
static YC_SHORT_BATCH: LazyLock<Regex> = LazyLock::new(|| re(r"\b([wsfx])'?(\d{2})\b"));
static YC_LONG_BATCH: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(winter|summer|spring|fall)\s+(\d{4})\b"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Round {
    /// Seed ($1.5M–$8M) or Series A ($8M–$25M).
    SeedOrA,
    /// Early Series B ($25M–$50M).
    EarlyB,
    Late,
    Small,
    Unknown,
}

fn classify_round(amount: Option<u64>, text: &str) -> Round {
    match amount {
        Some(a) if a < 1_500_000 => Round::Small,
        Some(a) if a <= 25_000_000 => Round::SeedOrA,
        Some(a) if a <= 50_000_000 => Round::EarlyB,
        Some(_) => Round::Late,
        None if SEED_A_STAGE.is_match(text) => Round::SeedOrA,
        None if SERIES_B_STAGE.is_match(text) => Round::EarlyB,
        None if LATE_STAGE.is_match(text) => Round::Late,
        None => Round::Unknown,
    }
}

fn yc_batch_year(stage_or_batch: &str) -> Option<i32> {
    let s = stage_or_batch.to_lowercase();
    if let Some(c) = YC_LONG_BATCH.captures(&s) {
        return c[2].parse().ok();
    }
    YC_SHORT_BATCH
        .captures(&s)
        .and_then(|c| c[2].parse::<i32>().ok())
        .map(|yy| 2000 + yy)
}

/// Deterministic outreach priority (roughly 40–115). The best applicable signal wins:
///
/// - Seed ($1.5M–$8M) / Series A ($8M–$25M) within 90 days: 85–95 + up to 15 freshness
/// - `Launch HN` within 90 days: 80 + up to 15 freshness
/// - YC batch 2024–2027: 65–74 (+4 when team size <= 50)
/// - Early Series B ($25M–$50M) / other recent funding: 55–68 + up to 8 freshness
/// - General leads (HN Who is Hiring, older signals): 45–55 + up to 8 freshness
///
/// plus +5 when team size is in the 10..=50 sweet spot.
pub fn compute_signal_score(lead: &RawStartupLead, today: NaiveDate) -> f64 {
    let text = format!("{} {} {}", lead.signal, lead.source, lead.stage_or_batch).to_lowercase();
    let age_days = lead.signal_date.map(|d| (today - d).num_days().max(0));
    let recent = age_days.is_some_and(|a| a <= FRESH_WINDOW_DAYS);
    let fresh = |max_bonus: f64| -> f64 {
        match age_days {
            Some(a) if a <= FRESH_WINDOW_DAYS => {
                max_bonus * (1.0 - a as f64 / FRESH_WINDOW_DAYS as f64)
            }
            _ => 0.0,
        }
    };

    // General lead (always applicable).
    let general_base = if WHO_IS_HIRING.is_match(&text) {
        52.0
    } else {
        47.0
    };
    let mut best = general_base + fresh(8.0);

    // Funding signals.
    if lead.amount_usd.is_some() || FUNDING_RE.is_match(&text) {
        let round = classify_round(lead.amount_usd, &text);
        let score = match (round, recent) {
            (Round::SeedOrA, true) => {
                let base = match lead.amount_usd {
                    Some(a) if (3_000_000..=15_000_000).contains(&a) => 95.0,
                    Some(_) => 88.0,
                    None => 90.0,
                };
                base + fresh(15.0)
            }
            (Round::SeedOrA, false) => 60.0,
            (Round::EarlyB, true) => 64.0 + fresh(8.0),
            (Round::EarlyB, false) => 55.0,
            (Round::Unknown, true) | (Round::Small, true) => 58.0 + fresh(8.0),
            (Round::Unknown, false) | (Round::Small, false) => 50.0,
            (Round::Late, _) => 45.0 + fresh(5.0),
        };
        best = best.max(score);
    }

    // Launch HN.
    if LAUNCH_HN.is_match(&text) {
        let score = if recent { 80.0 + fresh(15.0) } else { 55.0 };
        best = best.max(score);
    }

    // YC batch (recent batches rank above unknown-batch YC leads, which rank above old ones).
    let stage_lc = lead.stage_or_batch.to_lowercase();
    let is_yc = lead
        .yc_slug
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || YC_SOURCE.is_match(&text)
        || YC_SHORT_BATCH.is_match(&stage_lc);
    if is_yc {
        let score = match yc_batch_year(&stage_lc) {
            Some(year) if year >= 2024 => {
                let mut s = 65.0 + (year.min(2027) - 2024) as f64 * 3.0;
                if lead.team_size.is_some_and(|n| n <= 50) {
                    s += 4.0;
                }
                s
            }
            Some(_) => 50.0,
            None => 55.0,
        };
        best = best.max(score);
    }

    if lead.team_size.is_some_and(|n| (10..=50).contains(&n)) {
        best += 5.0;
    }

    // Pure software / AI startups rank above adjacent-industry SWE-hiring startups within the
    // same funding/signal tier.
    if is_software_ai_focused(lead) {
        best += 8.0;
    }

    (best * 10.0).round() / 10.0
}

/// Pure-tech signal across every target track (SWE, cloud / DevOps / infra & data center,
/// cybersecurity, enterprise systems / ERP, data / analytics). Matched against lowercased text.
static SW_AI_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(ai|a\.i\.|llm|agents?|agentic|software|saas|developer tools?|devtools?|api|cloud|infrastructure|data platform|cybersecurity|security|machine learning|mlops|coding|code|analytics|automation platform|devops|enterprise|erp|observability|identity|networking|data cent(?:er|re)s?)\b")
});
static NON_PURE_SW_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(other health care|health care|biotech|robotics|hardware|aerospace|satellite|energy|climate|logistics|manufacturing|motors?|medical|clinical|defense hardware)\b")
});

fn is_software_ai_focused(lead: &RawStartupLead) -> bool {
    if let Some(flag) = lead.sw_ai_focus {
        return flag;
    }
    let combined = format!(
        "{} {} {} {}",
        lead.company,
        lead.signal,
        lead.description.as_deref().unwrap_or(""),
        lead.notes.as_deref().unwrap_or("")
    )
    .to_lowercase();
    if NON_PURE_SW_TEXT.is_match(&combined) {
        return false;
    }
    SW_AI_TEXT.is_match(&combined)
        || combined.contains("other technology")
        || combined.contains("computers")
}

/// Sort leads by `signal_score` DESC, then `location_rank` ASC, `signal_date` DESC (undated
/// last), `company` ASC (case-insensitive), and `id` for determinism.
pub fn sort_outreach(leads: &mut [OutreachLead]) {
    leads.sort_by(|a, b| {
        b.signal_score
            .total_cmp(&a.signal_score)
            .then_with(|| a.location_rank.cmp(&b.location_rank))
            .then_with(
                || match (parse_date(&a.signal_date), parse_date(&b.signal_date)) {
                    (Some(x), Some(y)) => y.cmp(&x),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                },
            )
            .then_with(|| a.company.to_lowercase().cmp(&b.company.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn location_ranks() {
        assert_eq!(location_rank("Anywhere", false), 1);
        assert_eq!(location_rank("Remote in USA", false), 1);
        assert_eq!(location_rank("Austin, TX", true), 1);
        assert_eq!(location_rank("San Francisco, CA", false), 2);
        assert_eq!(location_rank("SF", false), 2);
        assert_eq!(location_rank("South San Francisco, CA", false), 2);
        assert_eq!(location_rank("Palo Alto, CA", false), 2);
        assert_eq!(location_rank("Mountain View, CA", false), 2);
        assert_eq!(location_rank("San Francisco Bay Area", false), 2);
        assert_eq!(location_rank("St. Louis, MO", false), 3);
        assert_eq!(location_rank("Saint Louis, Missouri", false), 3);
        assert_eq!(location_rank("Clayton, MO", false), 3);
        assert_eq!(location_rank("O’Fallon, MO", false), 3);
        assert_eq!(location_rank("Chicago, IL", false), 4);
        assert_eq!(location_rank("Evanston, IL", false), 4);
        assert_eq!(location_rank("New York, NY", false), 5);
        assert_eq!(location_rank("NYC", false), 5);
        assert_eq!(location_rank("US-NY-New York", false), 5);
        assert_eq!(location_rank("Brooklyn, NY", false), 5);
        assert_eq!(location_rank("Jersey City, NJ", false), 5);
        assert_eq!(location_rank("Austin, TX", false), 6);
        assert_eq!(location_rank("London, UK", false), 6);
        assert_eq!(location_rank("Bangalore, India", false), 6);
        assert_eq!(location_rank("", false), 6);
        // Look-alikes don't count.
        assert_eq!(location_rank("Rochester, New York", false), 6);
        assert_eq!(location_rank("St. Louis Park, MN", false), 6);
        assert_eq!(location_rank("Manhattan, KS", false), 6);
        assert_eq!(location_rank("Manhattan Beach, CA", false), 6);
        // Negated remote is not Remote.
        assert_eq!(location_rank("San Francisco, CA (Not Remote)", false), 2);
        assert_eq!(location_rank("Austin, TX - Non-Remote", false), 6);
    }

    #[test]
    fn multi_location_takes_best_rank() {
        assert_eq!(location_rank("Austin, TX; San Francisco, CA", false), 2);
        assert_eq!(
            location_rank("New York, NY; Chicago, IL; London, UK", false),
            4
        );
        assert_eq!(location_rank("Toronto, Canada; St. Louis, MO", false), 3);
        assert_eq!(location_rank("Seattle, WA; Remote", false), 1);
        assert_eq!(location_rank("Buffalo, New York; New York, NY", false), 5);
    }

    fn posting(id: &str, company: &str, date: &str, tier: u8, loc: u8) -> Posting {
        Posting {
            id: id.into(),
            company: company.into(),
            title: "Software Engineer Intern".into(),
            role_tier: tier,
            location_rank: loc,
            posted: date.into(),
            ..Default::default()
        }
    }

    #[test]
    fn exact_three_level_sort() {
        let mut v = vec![
            posting("a", "Zeta", "2026-11-01", 1, 1),
            posting("b", "Acme", "2026-12-01", 5, 1),
            posting("c", "Acme", "2026-12-01", 1, 6),
            posting("d", "Acme", "2026-12-01", 1, 2),
            posting("e", "Beta", "", 1, 1),
            posting("f", "acme", "2026-12-01", 1, 2),
            posting("g", "Gamma", "2026-12-01", 3, 1),
        ];
        // `updated` newer than `posted` counts as the row's date.
        v[0].updated = "2026-12-05".into();
        sort_postings(&mut v);
        let ids: Vec<&str> = v.iter().map(|p| p.id.as_str()).collect();
        // a (Dec 5 via updated) -> Dec 1 rows by tier then location (d/f tie -> company, then id)
        // -> undated last.
        assert_eq!(ids, vec!["a", "d", "f", "c", "g", "b", "e"]);
    }

    #[test]
    fn sort_is_deterministic_for_ties() {
        let mut v1 = vec![
            posting("2", "Beta", "2026-12-01", 1, 1),
            posting("1", "beta", "2026-12-01", 1, 1),
            posting("3", "Alpha", "2026-12-01", 1, 1),
        ];
        let mut v2 = v1.clone();
        v2.reverse();
        sort_postings(&mut v1);
        sort_postings(&mut v2);
        assert_eq!(v1, v2);
        assert_eq!(v1[0].company, "Alpha");
    }

    fn lead(
        signal: &str,
        source: &str,
        stage: &str,
        amount: Option<u64>,
        date: Option<&str>,
    ) -> RawStartupLead {
        RawStartupLead {
            company: "Acme".into(),
            signal: signal.into(),
            source: source.into(),
            stage_or_batch: stage.into(),
            amount_usd: amount,
            signal_date: date.map(d),
            ..Default::default()
        }
    }

    #[test]
    fn signal_score_priorities() {
        let today = d("2026-12-10");
        let seed_fresh = compute_signal_score(
            &lead(
                "Raised $4M Seed",
                "SEC Form D",
                "Seed",
                Some(4_000_000),
                Some("2026-12-05"),
            ),
            today,
        );
        let series_a = compute_signal_score(
            &lead(
                "Series A",
                "TechCrunch Venture",
                "Series A",
                Some(20_000_000),
                Some("2026-11-20"),
            ),
            today,
        );
        let seed_old_in_window = compute_signal_score(
            &lead(
                "Seed",
                "SEC Form D",
                "",
                Some(4_000_000),
                Some("2026-09-20"),
            ),
            today,
        );
        let launch_hn = compute_signal_score(
            &lead(
                "Launch HN: Acme (YC F26)",
                "HN Launch HN",
                "",
                None,
                Some("2026-12-01"),
            ),
            today,
        );
        let yc_recent = compute_signal_score(
            &lead("YC company", "yc-oss", "Fall 2026", None, None),
            today,
        );
        let yc_old = compute_signal_score(&lead("YC company", "yc-oss", "S21", None, None), today);
        let series_b = compute_signal_score(
            &lead(
                "Series B",
                "Crunchbase News",
                "Series B",
                Some(40_000_000),
                Some("2026-12-01"),
            ),
            today,
        );
        let general = compute_signal_score(
            &lead(
                "Who is Hiring comment",
                "HN Who is Hiring",
                "",
                None,
                Some("2026-12-01"),
            ),
            today,
        );
        let stale_seed = compute_signal_score(
            &lead(
                "Seed",
                "SEC Form D",
                "",
                Some(4_000_000),
                Some("2026-01-01"),
            ),
            today,
        );
        let mega = compute_signal_score(
            &lead(
                "Series D",
                "TechCrunch",
                "Series D",
                Some(300_000_000),
                Some("2026-12-01"),
            ),
            today,
        );

        assert!(seed_fresh > seed_old_in_window, "fresher is higher");
        assert!((85.0..=110.0).contains(&seed_fresh));
        assert!(series_a >= 85.0);
        assert!(seed_old_in_window > launch_hn - 15.0);
        assert!(seed_fresh > launch_hn);
        assert!(launch_hn > yc_recent);
        assert!((65.0..=78.0).contains(&yc_recent));
        assert!(yc_recent > series_b - 10.0);
        assert!((55.0..=76.0).contains(&series_b));
        assert!(series_b > general);
        assert!((45.0..=63.0).contains(&general));
        assert!(stale_seed < seed_old_in_window);
        assert!(mega < series_b);
        assert!(yc_old < yc_recent);
    }

    #[test]
    fn signal_score_team_size_bonus_and_determinism() {
        let today = d("2026-12-10");
        let mut l = lead("YC company", "yc-oss", "W26", None, None);
        let base = compute_signal_score(&l, today);
        l.team_size = Some(20);
        let boosted = compute_signal_score(&l, today);
        // +4 YC <= 50 boost and +5 sweet-spot bonus.
        assert!((boosted - base - 9.0).abs() < 1e-9, "{base} -> {boosted}");
        l.team_size = Some(120);
        assert_eq!(compute_signal_score(&l, today), base);
        assert_eq!(
            compute_signal_score(&l, today),
            compute_signal_score(&l, today)
        );
        // Future-dated signals are treated as today, never as negative age.
        let future = lead(
            "Seed",
            "SEC Form D",
            "",
            Some(4_000_000),
            Some("2026-12-20"),
        );
        assert_eq!(compute_signal_score(&future, today), 110.0);
    }

    #[test]
    fn outreach_sort_order() {
        let mk = |id: &str, company: &str, score: f64, loc: u8, date: &str| OutreachLead {
            id: id.into(),
            company: company.into(),
            signal_score: score,
            location_rank: loc,
            signal_date: date.into(),
            ..Default::default()
        };
        let mut v = vec![
            mk("1", "Low", 50.0, 1, "2026-12-01"),
            mk("2", "HighFar", 90.0, 6, "2026-12-01"),
            mk("3", "HighSF", 90.0, 2, "2026-11-01"),
            mk("4", "HighSFNewer", 90.0, 2, "2026-12-01"),
            mk("5", "HighSFUndated", 90.0, 2, ""),
            mk("6", "Top", 101.5, 6, ""),
            mk("7", "alpha", 90.0, 2, "2026-12-01"),
        ];
        sort_outreach(&mut v);
        let ids: Vec<&str> = v.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, vec!["6", "7", "4", "3", "5", "2", "1"]);
    }

    #[test]
    fn pure_software_ai_outranks_adjacent_industry_in_same_tier() {
        let today = d("2026-12-10");
        let pure_ai = RawStartupLead {
            company: "AgentFlow AI".into(),
            stage_or_batch: "Seed".into(),
            amount_usd: Some(8_000_000),
            signal: "Funding news: $8M Seed".into(),
            signal_date: Some(d("2026-12-08")),
            sw_ai_focus: Some(true),
            ..Default::default()
        };
        let adjacent_healthtech = RawStartupLead {
            company: "HealthOps".into(),
            stage_or_batch: "Seed".into(),
            amount_usd: Some(8_000_000),
            signal: "Funding news: $8M Seed".into(),
            signal_date: Some(d("2026-12-08")),
            sw_ai_focus: Some(false),
            ..Default::default()
        };
        assert!(
            compute_signal_score(&pure_ai, today)
                > compute_signal_score(&adjacent_healthtech, today)
        );
    }

    #[test]
    fn multi_track_text_earns_pure_tech_boost() {
        let today = d("2026-12-10");
        let lead = |description: &str| RawStartupLead {
            company: "Acme".into(),
            stage_or_batch: "Seed".into(),
            signal: "HN Who is Hiring".into(),
            signal_date: Some(d("2026-12-08")),
            description: Some(description.into()),
            ..Default::default()
        };
        let baseline = compute_signal_score(&lead("Builds furniture for offices"), today);
        for description in [
            "DevOps tooling for regulated teams",
            "Enterprise workflow suite for mid-market finance teams",
            "Modern ERP for distributors",
            "Observability for GPU clusters",
            "Identity governance for contractors",
            "Zero-trust networking for branch offices",
            "Data center capacity planning",
            "Liquid cooling controls for data centres",
        ] {
            let l = lead(description);
            assert!(is_software_ai_focused(&l), "{description}");
            assert!(compute_signal_score(&l, today) > baseline, "{description}");
        }
        // Adjacent-industry text still blocks the boost.
        assert!(!is_software_ai_focused(&lead("Data center energy procurement")));
    }
}
