//! Postings sort (freshness, role, season), location rank and tags, and outreach signal
//! scoring/ranking.

use crate::models::{OutreachLead, Posting, RawStartupLead};
use crate::pipeline::filter::{infer_role_track, is_us_or_unplaced_location, RoleTrack};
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
/// Kansas City metro on both sides of the state line.
static KANSAS_CITY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(kansas city|overland park|olathe|lenexa|leawood|shawnee|lee'?s summit|mission, (ks|kansas)|prairie village)\b",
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
    "shawnee, ok",
    "shawnee, oklahoma",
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
    } else if ST_LOUIS.is_match(&s) || KANSAS_CITY.is_match(&s) {
        3
    } else if CHICAGO.is_match(&s) {
        4
    } else if NYC.is_match(&s) || mentions_new_york_city(&s) {
        5
    } else {
        6
    }
}

/// `1` Remote, `2` SF/Bay Area, `3` St. Louis or Kansas City, `4` Chicago, `5` NYC, `6`
/// anywhere else (including international). Multi-location postings take the best (lowest)
/// rank. Used to order outreach leads; postings are not sorted by location.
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
// Location tags
// ---------------------------------------------------------------------------

/// Every tag [`posting_location_tags`] can return, in the order it returns them.
pub const LOCATION_TAGS: [&str; 8] = [
    "stl", "kc", "chicago", "remote", "midwest", "bay_area", "nyc", "other_us",
];

/// Midwest state codes (`Columbus, OH`, `US-MN-Minneapolis`), matched case-sensitively.
static MIDWEST_STATE_CODE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(,\s*|\bUS[-/\s]+)(MO|KS|IL|IA|IN|WI|MN|MI|OH|NE)\b"));
/// Lowercase codes only at the end of a segment (`waterloo, ia`), so `, in the US` is not Indiana.
static MIDWEST_STATE_CODE_END: LazyLock<Regex> =
    LazyLock::new(|| re(r",\s*(mo|ks|il|ia|in|wi|mn|mi|oh|ne)\s*$"));
static MIDWEST_PLACE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(missouri|kansas|illinois|iowa|indiana|wisconsin|minnesota|michigan|ohio|nebraska|indianapolis|cincinnati|cleveland|detroit|ann arbor|minneapolis|milwaukee|omaha|des moines|wichita|grand rapids)\b",
    )
});

/// Region tags for a posting's locations, for UI filters:
///
/// - `stl`, `kc`, `chicago`: the St. Louis, Kansas City and Chicago metros (suburbs included,
///   e.g. Edwardsville, Overland Park, Naperville); each also implies `midwest`.
/// - `midwest`: also any place in MO, KS, IL, IA, IN, WI, MN, MI, OH or NE.
/// - `remote`, `bay_area`, `nyc`.
/// - `other_us`: a US (or unplaced) location outside all of the above.
///
/// Tags follow [`LOCATION_TAGS`] order without repeats; non-US places get none.
pub fn posting_location_tags(locations: &str, remote: bool) -> Vec<&'static str> {
    let mut found = [false; LOCATION_TAGS.len()];
    let mut tag = |name: &str| {
        if let Some(i) = LOCATION_TAGS.iter().position(|t| *t == name) {
            found[i] = true;
        }
    };
    if remote {
        tag("remote");
    }
    for segment in locations.split([';', '|', '\n']) {
        let original = segment.trim();
        if original.is_empty() {
            continue;
        }
        let mut s = original.to_lowercase().replace(['’', '‘'], "'");
        for lookalike in LOOKALIKES {
            s = s.replace(lookalike, " ");
        }
        let mut placed = false;
        if REMOTE_LOC.is_match(&NEGATED_REMOTE_LOC.replace_all(&s, " ")) {
            tag("remote");
            placed = true;
        }
        for (metro, name) in [
            (&ST_LOUIS, "stl"),
            (&KANSAS_CITY, "kc"),
            (&CHICAGO, "chicago"),
        ] {
            if metro.is_match(&s) {
                tag(name);
                tag("midwest");
                placed = true;
            }
        }
        if MIDWEST_STATE_CODE.is_match(original)
            || MIDWEST_STATE_CODE_END.is_match(&s)
            || MIDWEST_PLACE.is_match(&s)
        {
            tag("midwest");
            placed = true;
        }
        if BAY_AREA.is_match(&s) {
            tag("bay_area");
            placed = true;
        }
        if NYC.is_match(&s) || mentions_new_york_city(&s) {
            tag("nyc");
            placed = true;
        }
        if !placed && is_us_or_unplaced_location(original) {
            tag("other_us");
        }
    }
    LOCATION_TAGS
        .iter()
        .zip(found)
        .filter(|(_, hit)| *hit)
        .map(|(name, _)| *name)
        .collect()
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

/// Role priority for sorting: `1` SWE and FDE, `2` Cloud / DevOps, `3` Cybersecurity, `4`
/// anything else. A blank track (rows older than the column) is inferred from the title.
pub fn role_priority(role_track: &str, title: &str) -> u8 {
    let track = match role_track.trim() {
        "" => Some(infer_role_track(title)),
        key => RoleTrack::from_key(key),
    };
    track.map_or(4, RoleTrack::priority)
}

/// Season priority for sorting: `1` Summer 2027, `2` Fall 2027, `3` a co-op or a bare 2027,
/// `4` unspecified. A posting listing several seasons takes its best.
pub fn season_priority(seasons: &str) -> u8 {
    seasons
        .split(';')
        .map(|s| {
            let s = s.trim().to_ascii_lowercase();
            if s.contains("summer 2027") {
                1
            } else if s.contains("fall 2027") || s.contains("autumn 2027") {
                2
            } else if s.contains("co-op") || s.contains("coop") || s.contains("2027") {
                3
            } else {
                4
            }
        })
        .min()
        .unwrap_or(4)
}

/// Default postings order:
/// 1. freshness: `max(posted, updated)` DESC (undated rows last)
/// 2. role: [`role_priority`] ASC, then `role_tier` ASC (Full Stack after general SWE, ...)
/// 3. season: [`season_priority`] ASC
///
/// then `company` (case-insensitive), `title`, `id` ascending as deterministic tie-breakers.
/// Location does not affect the order.
pub fn sort_postings(postings: &mut [Posting]) {
    postings.sort_by_cached_key(|p| {
        let date = latest_date(&p.posted, &p.updated);
        (
            date.is_none(),
            Reverse(date),
            role_priority(&p.role_track, &p.title),
            p.role_tier,
            season_priority(&p.seasons),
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
    fn kansas_city_metro_ranks_with_st_louis() {
        for loc in [
            "Kansas City, MO",
            "Kansas City, KS",
            "Overland Park, KS",
            "Olathe, KS",
            "Lenexa, Kansas",
            "Leawood, KS",
            "Shawnee, KS",
            "Lee's Summit, MO",
            "Lee’s Summit, MO",
            "Mission, KS",
            "Prairie Village, KS",
        ] {
            assert_eq!(location_rank(loc, false), 3, "{loc}");
            assert_eq!(
                posting_location_tags(loc, false),
                ["kc", "midwest"],
                "{loc}"
            );
        }
        assert_eq!(location_rank("Shawnee, OK", false), 6);
        assert_eq!(location_rank("Mission Viejo, CA", false), 6);
    }

    #[test]
    fn location_tags_cover_metros_regions_and_other_us() {
        let tags = |loc: &str| posting_location_tags(loc, false);
        assert_eq!(tags("St. Louis, MO"), ["stl", "midwest"]);
        assert_eq!(tags("Edwardsville, IL"), ["stl", "midwest"]);
        assert_eq!(tags("Chicago, IL"), ["chicago", "midwest"]);
        assert_eq!(tags("Naperville, IL"), ["chicago", "midwest"]);
        assert_eq!(tags("Columbus, OH"), ["midwest"]);
        assert_eq!(tags("Minneapolis, Minnesota"), ["midwest"]);
        assert_eq!(tags("US-MN-Eagan"), ["midwest"]);
        assert_eq!(tags("Waterloo, ia"), ["midwest"]);
        assert_eq!(tags("San Francisco, CA"), ["bay_area"]);
        assert_eq!(tags("New York, NY"), ["nyc"]);
        assert_eq!(tags("Remote - US"), ["remote"]);
        assert_eq!(tags("Austin, TX"), ["other_us"]);
        assert_eq!(tags("Austin"), ["other_us"]);
        assert_eq!(tags("Little Rock, Arkansas"), ["other_us"]);
        assert_eq!(tags("St. Louis Park, MN"), ["midwest"]);
        assert!(tags("London, UK").is_empty());
        assert!(tags("Toronto, ON, Canada").is_empty());
        assert!(tags("").is_empty());
        assert_eq!(
            tags("St. Louis, MO; Kansas City, MO; Seattle, WA; Remote"),
            ["stl", "kc", "remote", "midwest", "other_us"]
        );
        assert_eq!(
            posting_location_tags("Chicago, IL", true),
            ["chicago", "remote", "midwest"]
        );
        assert!(tags("San Francisco, CA (Not Remote)") == ["bay_area"]);
        for tag in tags("St. Louis, MO; Overland Park, KS; Chicago; Remote; SF; NYC; Dallas, TX") {
            assert!(LOCATION_TAGS.contains(&tag));
        }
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

    fn posting(
        id: &str,
        company: &str,
        date: &str,
        track: &str,
        tier: u8,
        seasons: &str,
    ) -> Posting {
        Posting {
            id: id.into(),
            company: company.into(),
            title: "Software Engineer Intern".into(),
            role_tier: tier,
            role_track: track.into(),
            seasons: seasons.into(),
            posted: date.into(),
            ..Default::default()
        }
    }

    #[test]
    fn sort_is_freshness_then_role_then_season() {
        const S: &str = "Summer 2027";
        let mut v = vec![
            posting("a", "Zeta", "2026-11-01", "swe", 1, S),
            posting("b", "Acme", "2026-12-01", "data_eng", 5, S),
            posting("c", "Acme", "2026-12-01", "cybersecurity", 4, S),
            posting("d", "Acme", "2026-12-01", "cloud_devops", 4, S),
            posting("e", "Beta", "", "swe", 1, S),
            posting("f", "Acme", "2026-12-01", "fde", 3, S),
            posting("g", "Gamma", "2026-12-01", "swe", 1, "unspecified"),
            posting("h", "Gamma", "2026-12-01", "swe", 1, "Fall 2027"),
            posting("i", "Gamma", "2026-12-01", "swe", 1, "Co-op 2027"),
            posting(
                "j",
                "Gamma",
                "2026-12-01",
                "swe",
                1,
                "Fall 2027; Summer 2027",
            ),
            posting("k", "acme", "2026-12-01", "swe", 2, S),
            posting("l", "Acme", "2026-12-01", "swe", 1, "2027"),
        ];
        // `updated` newer than `posted` counts as the row's date.
        v[0].updated = "2026-12-05".into();
        // Location no longer orders postings.
        v[6].location_rank = 1;
        v[9].location_rank = 6;
        sort_postings(&mut v);
        let ids: Vec<&str> = v.iter().map(|p| p.id.as_str()).collect();
        // a (Dec 5 via updated), then Dec 1: SWE tier 1 by season (j summer, h fall, l/i 2027 /
        // co-op by company, g unspecified), SWE tier 2, FDE, Cloud, Cyber, other; undated last.
        assert_eq!(
            ids,
            vec!["a", "j", "h", "l", "i", "g", "k", "f", "d", "c", "b", "e"]
        );
    }

    #[test]
    fn role_and_season_priorities() {
        assert_eq!(role_priority("swe", ""), 1);
        assert_eq!(role_priority("fde", ""), 1);
        assert_eq!(role_priority("cloud_devops", ""), 2);
        assert_eq!(role_priority("cybersecurity", ""), 3);
        for other in ["data_eng", "solutions", "enterprise", "unknown"] {
            assert_eq!(role_priority(other, ""), 4, "{other}");
        }
        // Rows saved before `role_track` existed are inferred from the title.
        assert_eq!(role_priority("", "Site Reliability Engineer Intern"), 2);
        assert_eq!(role_priority(" ", "Software Engineer Intern"), 1);

        assert_eq!(season_priority("Summer 2027"), 1);
        assert_eq!(season_priority("Fall 2027"), 2);
        assert_eq!(season_priority("Co-op 2027"), 3);
        assert_eq!(season_priority("2027"), 3);
        assert_eq!(season_priority("unspecified"), 4);
        assert_eq!(season_priority(""), 4);
        assert_eq!(season_priority("Fall 2027; Summer 2027"), 1);
    }

    #[test]
    fn sort_is_deterministic_for_ties() {
        let mut v1 = vec![
            posting("2", "Beta", "2026-12-01", "swe", 1, "Summer 2027"),
            posting("1", "beta", "2026-12-01", "swe", 1, "Summer 2027"),
            posting("3", "Alpha", "2026-12-01", "swe", 1, "Summer 2027"),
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
