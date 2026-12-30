//! Every source parser against a recorded (trimmed, sanitized) snapshot in `tests/fixtures/`,
//! followed by filter -> dedupe -> sort -> merge over the parsed data.

use chrono::{Days, Local, NaiveDate};
use job_hunt::config::FiltersConfig;
use job_hunt::models::{Posting, RawPosting, SourceResult, SourceStatus};
use job_hunt::orchestrator::raw_to_posting;
use job_hunt::pipeline::{dedupe, filter, rank};
use job_hunt::sources::{
    ats, funding_rss, github_lists, hn, partition_source_outcomes, sec_form_d, vc_boards, yc,
};
use job_hunt::storage::{self, merge::merge_postings};
use std::collections::HashMap;

const SIMPLIFY: &str = include_str!("fixtures/simplify.json");
const APPLYGUY: &str = include_str!("fixtures/applyguy.json");
const VANSHB03: &str = include_str!("fixtures/vanshb03.json");
const SPEEDYAPPLY: &str = include_str!("fixtures/speedyapply.md");
const JOBRIGHT: &str = include_str!("fixtures/jobright.md");
const GREENHOUSE: &str = include_str!("fixtures/greenhouse.json");
const LEVER: &str = include_str!("fixtures/lever.json");
const ASHBY: &str = include_str!("fixtures/ashby.json");
const WORKDAY: &str = include_str!("fixtures/workday.json");
const SMARTRECRUITERS: &str = include_str!("fixtures/smartrecruiters.json");
const RIPPLING: &str = include_str!("fixtures/rippling.json");
const GEM: &str = include_str!("fixtures/gem.json");
const GETRO: &str = include_str!("fixtures/getro.html");
const CONSIDER_PAGE: &str = include_str!("fixtures/consider_page.html");
const CONSIDER_JOBS: &str = include_str!("fixtures/consider_jobs.json");
const A16Z: &str = include_str!("fixtures/a16z.html");
const GREYLOCK: &str = include_str!("fixtures/greylock.html");
const YC_OSS: &str = include_str!("fixtures/yc_oss.json");
const YC_PAGE: &str = include_str!("fixtures/yc_data_page.html");
const FORM_D: &str = include_str!("fixtures/sec_form_d.xml");
const RSS: &str = include_str!("fixtures/funding_rss.xml");
const HN_LAUNCH: &str = include_str!("fixtures/hn_launch.json");
const HN_WIH: &str = include_str!("fixtures/hn_wih.json");

const WORKDAY_BOARD: &str = "nvidia.wd5.myworkdayjobs.com/NVIDIAExternalCareerSite";

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

/// The day the snapshots were taken.
fn snapshot_day() -> NaiveDate {
    day(2026, 12, 10)
}

fn find<'a>(postings: &'a [RawPosting], title: &str) -> &'a RawPosting {
    postings
        .iter()
        .find(|p| p.title.trim() == title)
        .unwrap_or_else(|| panic!("no posting titled `{title}`"))
}

/// Every parsed posting must be usable downstream.
fn assert_well_formed(postings: &[RawPosting]) {
    assert!(!postings.is_empty());
    for p in postings {
        assert!(!p.source.is_empty(), "{p:?}");
        assert!(!p.company.is_empty(), "{p:?}");
        assert!(!p.title.is_empty(), "{p:?}");
        assert!(p.url.starts_with("https://"), "{p:?}");
    }
}

fn all_locations_filters() -> FiltersConfig {
    FiltersConfig {
        us_only: false,
        ..FiltersConfig::default()
    }
}

fn kept_titles(postings: &[RawPosting]) -> Vec<&str> {
    let filters = all_locations_filters();
    postings
        .iter()
        .filter(|p| filter::filter_posting(p, &filters).is_some())
        .map(|p| p.title.trim())
        .collect()
}

fn simplify() -> Vec<RawPosting> {
    let (p, w) = github_lists::parse_simplify_json(SIMPLIFY, "simplify").unwrap();
    assert!(w.is_empty(), "{w:?}");
    p
}

fn applyguy() -> Vec<RawPosting> {
    let (p, w) = github_lists::parse_applyguy_json(APPLYGUY).unwrap();
    assert!(w.is_empty(), "{w:?}");
    p
}

fn vanshb03() -> Vec<RawPosting> {
    let (p, w) = github_lists::parse_vanshb03_json(VANSHB03).unwrap();
    assert!(w.is_empty(), "{w:?}");
    p
}

fn speedyapply() -> Vec<RawPosting> {
    let (p, w) = github_lists::parse_speedyapply_markdown(SPEEDYAPPLY, snapshot_day()).unwrap();
    assert!(w.is_empty(), "{w:?}");
    p
}

fn jobright() -> Vec<RawPosting> {
    // Taken a week after the other snapshots. Its dates have no year.
    let (p, w) = github_lists::parse_jobright_markdown(JOBRIGHT, "jobright", day(2026, 12, 17)).unwrap();
    assert!(w.is_empty(), "{w:?}");
    p
}

// ---------------------------------------------------------------- GitHub trackers

#[test]
fn simplify_snapshot() {
    let p = simplify();
    assert_well_formed(&p);
    assert_eq!(p.len(), 9);
    assert!(p.iter().all(|p| p.source == "simplify" && p.source_is_internship));

    let cibc = &p[0];
    assert_eq!(cibc.company, "CIBC");
    assert_eq!(cibc.seasons, ["Summer 2027"]);
    assert_eq!(cibc.degrees, ["Bachelor's"]);
    assert_eq!(cibc.locations, ["Chicago, IL"]);
    assert!(cibc.posted.is_some() && cibc.updated >= cibc.posted);

    assert_eq!(find(&p, "Cloud Software Engineer Intern").seasons, ["N/A"]);
    assert_eq!(find(&p, "Applied Scientist Intern").degrees, ["PhD"]);
    assert_eq!(p.iter().filter(|p| !p.active).count(), 1);
}

#[test]
fn simplify_filtering_keeps_swe_and_recent_seasonless_only() {
    let p = simplify();
    let filters = FiltersConfig::default();
    let kept: Vec<&str> = p
        .iter()
        .filter(|p| filter::filter_posting(p, &filters).is_some())
        .map(|p| p.company.as_str())
        .collect();
    // Dropped: PhD-only (Amazon), hardware, product management, and the inactive listing.
    assert_eq!(
        kept,
        ["CIBC", "PTC", "Pinterest", "Emerson Electric", "Hypercubic"]
    );
}

#[test]
fn applyguy_snapshot_prefers_direct_listing_url() {
    let p = applyguy();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    assert!(p.iter().all(|p| p.source == "applyguy"));
    assert!(p.iter().all(|p| !p.url.contains("applyguy.ai")));
    assert_eq!(p[0].company, "Cibc");
    assert_eq!(p[0].posted, Some(day(2026, 12, 3)));
    assert_eq!(p[0].seasons, ["Summer 2027"]);

    let kept = kept_titles(&p);
    assert!(kept.contains(&"2027 Summer Intern - Software Engineering"));
    assert!(!kept.contains(&"Product Management Intern"));
    assert!(
        !kept.iter().any(|t| t.contains("Software Test Engineer")),
        "QA-only roles are excluded: {kept:?}"
    );
}

#[test]
fn vanshb03_snapshot_qualifies_bare_season_names() {
    let p = vanshb03();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    assert!(p.iter().all(|p| p.source == "vanshb03"));
    assert_eq!(p[0].company, "Lockheed Martin");
    assert_eq!(p[0].seasons, ["Summer 2027"]);
    assert_eq!(find(&p, "Software Engineer Co-op").seasons, ["Spring 2027"]);

    let kept = kept_titles(&p);
    assert!(kept.contains(&"Software Engineer Intern, Simulation"));
    assert!(
        !kept.contains(&"Software Engineer Co-op"),
        "Spring 2027 only is out of window"
    );
    assert!(!kept.contains(&"System Test Automation Engineer Intern"));
}

#[test]
fn speedyapply_snapshot() {
    let p = speedyapply();
    assert_well_formed(&p);
    assert_eq!(p.len(), 6);
    assert_eq!(p[0].company, "Pinterest");
    assert_eq!(p[0].url, "https://www.pinterestcareers.com/jobs/?gh_jid=8443043");
    assert_eq!(p[0].posted, Some(day(2026, 12, 8)), "age `2d`");
    assert_eq!(p[1].company, "Amazon");
    assert_eq!(p[1].locations, ["San Francisco, CA"]);
    assert!(p.iter().all(|p| p.seasons.is_empty()));
}

#[test]
fn jobright_snapshot() {
    let p = jobright();
    assert_well_formed(&p);
    assert_eq!(p.len(), 10);
    assert!(p.iter().all(|p| p.source == "jobright"
        && p.source_is_internship
        && p.seasons.is_empty()
        && p.source_id.as_deref().is_some_and(|id| id.len() == 24 && p.url.contains(id))));

    assert_eq!(p[0].company, "Formlabs");
    assert_eq!(p[0].title, "Print Pipeline Software Intern (Summer 2027)");
    assert_eq!(p[0].locations, ["Somerville, MA, United States"]);
    assert_eq!(p[0].posted, Some(day(2026, 12, 17)));
    assert_eq!(p[0].remote, Some(false));

    // `↳` rows, one of them below a title with its own brackets.
    let quantum = find(&p, "Quantum Cloud Services Software Development Intern - 2027");
    assert_eq!(quantum.company, "IBM");
    let figure = find(&p, "Embedded Software Engineering Intern [Summer 2027]");
    assert_eq!(figure.company, "Figure");
    assert_eq!(figure.posted, Some(day(2026, 12, 16)));

    let remote = find(&p, "Software Architecture Engineer Intern");
    assert_eq!(remote.remote, Some(true));
    assert_eq!(remote.locations, ["United States"]);
    assert_eq!(p.iter().filter(|p| p.remote == Some(true)).count(), 2);
    assert_eq!(find(&p, "Front End Developer - Internship").company, "NirApad9");

    // Dropped: QA, Ph.D., and a title with no software role word ("Middleware Intern").
    assert_eq!(
        kept_titles(&p),
        [
            "Print Pipeline Software Intern (Summer 2027)",
            "Quantum Cloud Services Software Development Intern - 2027",
            "Embedded Software Engineering Intern [Summer 2027]",
            "Software Engineering Internship - Create, Onboarding & Learning Team",
            "Software Engineering Intern - Vehicle Controls (May - December 2027)",
            "Software Architecture Engineer Intern",
            "Front End Developer - Internship",
        ]
    );
}

// ---------------------------------------------------------------- ATS APIs

#[test]
fn greenhouse_snapshot() {
    let p = ats::parse_greenhouse_json("Figma", "figma", GREENHOUSE).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 5);
    assert!(p
        .iter()
        .all(|p| p.source == "ats:Figma" && p.ats.as_deref() == Some("greenhouse")));
    let swe = find(&p, "Software Engineer Intern (Summer 2027)");
    assert_eq!(swe.source_id.as_deref(), Some("6143238004"));
    assert_eq!(swe.posted, Some(day(2026, 9, 14)));
    assert_eq!(swe.updated, Some(day(2026, 10, 27)));

    // London stays with us_only=false; PhD, design, and the non-intern role go.
    assert_eq!(
        kept_titles(&p),
        [
            "Software Engineer Intern (Summer 2027)",
            "Software Engineer Intern (London, United Kingdom) (Summer 2027)",
        ]
    );
}

#[test]
fn lever_snapshot() {
    let p = ats::parse_lever_json("Palantir", "palantir", LEVER).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    let fde = find(&p, "Forward Deployed Software Engineer, Internship - Commercial");
    assert!(fde.source_is_internship);
    assert_eq!(fde.locations, ["Seoul, South Korea"]);
    assert_eq!(fde.remote, Some(false));
    assert_eq!(fde.posted, Some(day(2026, 8, 10)));
    assert!(!find(&p, "Administrative Business Partner").source_is_internship);

    assert_eq!(kept_titles(&p), [fde.title.as_str()]);
    let meta = filter::filter_posting(fde, &all_locations_filters()).unwrap();
    assert_eq!(meta.role_tier, 3);
}

#[test]
fn ashby_snapshot() {
    let p = ats::parse_ashby_json("Notion", "notion", ASHBY).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    let swe = find(&p, "Software Engineer Intern (Summer 2027)");
    assert_eq!(
        swe.locations,
        ["San Francisco, California", "New York, New York"]
    );
    assert_eq!(swe.remote, Some(true));
    assert_eq!(swe.posted, Some(day(2026, 8, 14)));
    assert!(p.iter().all(|p| p.source_is_internship && p.active));

    let kept = kept_titles(&p);
    assert_eq!(kept.len(), 3, "{kept:?}");
    assert!(!kept.contains(&"Product Design Intern (Summer 2027)"));
}

#[test]
fn workday_snapshot() {
    let p = ats::parse_workday_json("NVIDIA", WORKDAY_BOARD, WORKDAY).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    let swe = find(&p, "Software Engineering Intern");
    assert_eq!(
        swe.url,
        "https://nvidia.wd5.myworkdayjobs.com/NVIDIAExternalCareerSite/job/Armenia-Yerevan/Software-Engineering-Intern_JR2030226"
    );
    // Relative labels resolve against the day the parser runs.
    let today = Local::now().date_naive();
    assert_eq!(swe.posted, today.checked_sub_days(Days::new(17)));
    assert_eq!(find(&p, "DFT Intern - 2027").posted, None, "`30+ Days Ago`");

    let kept = kept_titles(&p);
    assert!(kept.contains(&"Software Engineering Intern"), "{kept:?}");
    assert!(!kept.contains(&"Director, International Tax Planning"));
}

#[test]
fn smartrecruiters_snapshot() {
    let p = ats::parse_smartrecruiters_json("Bosch", "BoschGroup", SMARTRECRUITERS).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 3);
    assert_eq!(
        p[0].url,
        "https://jobs.smartrecruiters.com/BoschGroup/744000166550129"
    );
    assert_eq!(p[0].locations, ["Clayton, VIC, au"]);
    assert_eq!(p[0].remote, Some(false));
    assert_eq!(p[0].posted, Some(day(2026, 12, 10)));
}

#[test]
fn rippling_snapshot_merges_per_location_rows() {
    let p = ats::parse_rippling_json("Rippling", "rippling", RIPPLING).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 3, "4 rows, one job listed in two cities");
    let growth = find(&p, "Growth Manager, International Cross-Sell");
    assert_eq!(growth.locations, ["San Francisco, CA", "New York, NY"]);

    let kept = kept_titles(&p);
    assert!(kept.contains(&"Machine Learning Software Engineer Intern - Summer 2027"));
    assert!(!kept.contains(&"Growth Manager, International Cross-Sell"));
}

#[test]
fn gem_snapshot() {
    let p = ats::parse_gem_json("Nominal", "nominal", GEM).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    let swe = find(&p, "Software Engineer - Internship (Summer 2027)");
    assert!(swe.source_is_internship);
    assert_eq!(swe.locations, ["New York, United States"]);
    assert_eq!(swe.remote, Some(false));
    assert_eq!(swe.posted, Some(day(2026, 9, 10)));
    assert_eq!(swe.updated, Some(day(2026, 11, 23)));

    let kept = kept_titles(&p);
    assert!(kept.contains(&"Software Engineer - Internship (Summer 2027)"));
    assert!(!kept.contains(&"Product Designer - Internship (Summer 2027)"));
    assert!(!kept.contains(&"Mission Operations Engineer"));
}

// ---------------------------------------------------------------- VC boards

#[test]
fn getro_snapshot() {
    let (p, companies, warnings) = vc_boards::parse_getro_html("Accel", GETRO).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 3);
    assert_eq!(companies.len(), 3);
    assert_eq!(p[0].source, "getro:Accel");
    assert_eq!(p[0].company, "Tessian");
    assert_eq!(p[0].title, "Software Engineer Intern");
    assert_eq!(p[0].remote, Some(false));
    assert_eq!(p[2].locations, ["London, UK"]);
    // `headCount` here is a size-bucket code, not a number of people.
    assert!(companies.iter().all(|c| c.staff_count.is_none()));
    // Only page one was recorded, so the board must report itself as truncated.
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("3 of 17986"), "{warnings:?}");
}

#[test]
fn consider_snapshot() {
    assert_eq!(
        vc_boards::parse_consider_csrf(CONSIDER_PAGE).as_deref(),
        Some("FIXTURE-csrf-token-0000")
    );
    let (p, companies, warnings) =
        vc_boards::parse_consider_jobs_json("Sequoia", CONSIDER_JOBS).unwrap();
    assert_well_formed(&p);
    assert_eq!(p.len(), 3);
    assert_eq!(p[0].source, "consider:Sequoia");
    assert_eq!(p[0].company, "AMP Sortation");
    assert_eq!(p[0].locations, ["Louisville, Colorado", "Portsmouth, Virginia"]);
    assert_eq!(p[0].posted, Some(day(2026, 12, 10)));
    assert_eq!(p[1].remote, Some(true));
    assert_eq!(companies[0].domain.as_deref(), Some("ampsortation.com"));
    assert_eq!(companies[0].staff_count, Some(296));
    assert!(warnings[0].contains("3 of 11406"), "{warnings:?}");
}

fn a16z() -> Vec<RawPosting> {
    let (p, w) =
        vc_boards::parse_ssr_board_html("a16z", "https://jobs.a16z.com/jobs?q=intern", A16Z)
            .unwrap();
    assert!(w.is_empty(), "{w:?}");
    p
}

#[test]
fn a16z_snapshot() {
    let p = a16z();
    assert_well_formed(&p);
    assert_eq!(p.len(), 4);
    assert!(p.iter().all(|p| p.source == "ssr:a16z"));
    assert_eq!(p[0].company, "Asana");
    assert_eq!(p[0].title, "Software Engineer Intern");
    assert_eq!(p[0].locations, ["Vancouver, BC"]);
    assert_eq!(p[0].posted, Some(day(2026, 12, 10)));
    assert_eq!(p[0].url, "https://www.asana.com/jobs/apply/8443370?gh_jid=8443370");
    assert_eq!(p[2].company, "Atlys");
    assert_eq!(p[2].locations, ["India"]);

    let kept = kept_titles(&p);
    assert!(kept.contains(&"Software Engineer Intern"));
    assert!(!kept.contains(&"Growth Intern"));
    assert!(!kept.contains(&"2027 Summer Intern, PhD, Research Scientist Intern"));
}

#[test]
fn a16z_location_survives_a_leading_salary() {
    let p = a16z();
    assert_eq!(
        find(&p, "Engineering Intern").locations,
        ["San Francisco, California, United States"]
    );
}

#[test]
fn greylock_snapshot() {
    let (p, w) =
        vc_boards::parse_ssr_board_html("Greylock", "https://jobs.greylock.com/jobs", GREYLOCK)
            .unwrap();
    assert!(w.is_empty(), "{w:?}");
    assert_well_formed(&p);
    assert_eq!(p.len(), 3);
    assert_eq!(p[0].source, "ssr:Greylock");
    assert_eq!(p[0].company, "Braintrust Data");
    assert_eq!(p[0].locations, ["United States"]);
    assert_eq!(p[0].remote, Some(true));
    assert!(p[0].url.starts_with("https://jobs.ashbyhq.com/Braintrust/"));
    let netic = find(&p, "Software Engineer, Gap Year");
    assert_eq!(netic.company, "Netic");
    assert_eq!(netic.locations, ["San Francisco, United States"]);
    let today = Local::now().date_naive();
    assert_eq!(netic.posted, today.checked_sub_days(Days::new(7)));
    assert!(kept_titles(&p).is_empty(), "none of these are internships");
}

// ---------------------------------------------------------------- startup discovery

#[test]
fn yc_oss_snapshot() {
    let index = yc::YcIndex::from_json(YC_OSS).unwrap();
    assert_eq!(index.companies.len(), 5);
    assert_eq!(index.lookup("Greptile", None).unwrap().slug, "greptile");
    assert_eq!(
        index
            .lookup("Unrelated Name", Some("https://reducto.ai/about"))
            .unwrap()
            .slug,
        "reducto"
    );

    let all_leads = index.recent_leads(&all_locations_filters());
    let all_slugs: Vec<_> = all_leads.iter().filter_map(|l| l.yc_slug.as_deref()).collect();
    assert_eq!(all_slugs, ["greptile", "reducto", "momentic", "telli"]);
    assert!(all_leads.iter().all(|l| l.source == "yc"));

    // Default us_only=true drops Berlin-based `telli`.
    let us_leads = index.recent_leads(&FiltersConfig::default());
    let us_slugs: Vec<_> = us_leads.iter().filter_map(|l| l.yc_slug.as_deref()).collect();
    assert_eq!(us_slugs, ["greptile", "reducto", "momentic"]);
}

#[test]
fn yc_data_page_snapshot_has_founders_and_intern_jobs() {
    let e = yc::parse_yc_data_page(YC_PAGE, "ycombinator").unwrap();
    assert_eq!(e.slug, "telli");
    assert_eq!(e.team_size, Some(45));
    assert_eq!(e.batch.as_deref(), Some("Fall 2024"));
    assert_eq!(e.website.as_deref(), Some("https://telli.com"));
    assert_eq!(e.founders.len(), 3);
    let founder = &e.founders[0];
    assert_eq!(founder.name, "Test Founder Alpha");
    assert_eq!(
        founder.bio.as_deref(),
        Some("Synthetic bio for founder Alpha & co.")
    );
    assert!(founder.linkedin.as_deref().unwrap().contains("linkedin.com/in/"));
    assert!(founder.x.is_some());

    assert_eq!(e.intern_postings.len(), 3, "full-time jobs are not routed");
    assert_well_formed(&e.intern_postings);
    assert!(e.intern_postings.iter().all(|p| p.source_is_internship
        && p.url.starts_with("https://www.ycombinator.com/companies/telli/jobs/")));
}

#[test]
fn sec_form_d_snapshot() {
    let filed = Some(day(2026, 12, 4));
    let f = sec_form_d::parse_form_d_xml(FORM_D, "0002055215-26-000003", "0002055215", filed)
        .unwrap();
    assert_eq!(f.entity_name, "Cura Inc.");
    assert_eq!(f.entity_type, "Corporation");
    assert_eq!(f.city, "CAMPBELL");
    assert_eq!(f.state, "CA");
    assert_eq!(f.industry_group, "Other Technology");
    assert_eq!(f.total_offering_usd, Some(3_000_000));
    assert_eq!(f.total_amount_sold_usd, Some(500_000));
    assert_eq!(f.filed_date, filed);
    let names: Vec<_> = f.executives.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["Pat Example", "Sam Placeholder"], "officer ranks first");

    assert!(sec_form_d::is_target_tech_form_d(&f, 1_500_000, 50_000_000));
    assert!(!sec_form_d::is_target_tech_form_d(&f, 5_000_000, 50_000_000));
}

#[test]
fn funding_rss_snapshot() {
    let items = funding_rss::parse_rss_xml("crunchbase", RSS).unwrap();
    assert_eq!(items.len(), 5);
    assert!(items
        .iter()
        .all(|i| i.pub_date.is_some() && i.link.starts_with("https://") && !i.description.is_empty()));
    assert_eq!(items[0].pub_date, Some(day(2026, 12, 10)));

    let candidates: Vec<&str> = items
        .iter()
        .filter(|i| funding_rss::is_funding_candidate(i))
        .map(|i| i.title.as_str())
        .collect();
    // The two startup rounds pass; the sector roundup and both VC fund stories do not.
    assert_eq!(candidates.len(), 2, "{candidates:?}");
    assert!(candidates[0].contains("Lenora Health"));
    assert!(candidates[1].contains("$6.5M"));
}

#[test]
fn hn_launch_snapshot() {
    let hits = hn::parse_hn_algolia_json(HN_LAUNCH).unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().all(|h| !h.object_id.is_empty()
        && h.title.as_deref().is_some_and(|t| t.starts_with("Launch HN:"))
        && h.story_text.is_some()
        && h.created_at.is_some()));
    assert_eq!(hits[0].url, None);
    assert_eq!(hits[2].url.as_deref(), Some("https://momentic.ai/"));
}

#[test]
fn hn_who_is_hiring_snapshot() {
    let hits = hn::parse_hn_algolia_json(HN_WIH).unwrap();
    assert_eq!(hits.len(), 6);
    let candidates: Vec<bool> = hits
        .iter()
        .map(|h| hn::is_wih_startup_candidate(h.comment_text.as_deref().unwrap()))
        .collect();
    // Four company ads; a "SEEKING WORK" post and a reply are not.
    assert_eq!(candidates, [true, true, true, true, false, false]);
}

// ---------------------------------------------------------------- end to end

/// Every postings fixture, parsed as one scan would see it.
fn all_raw_postings() -> Vec<RawPosting> {
    let mut raw = Vec::new();
    raw.extend(simplify());
    raw.extend(applyguy());
    raw.extend(vanshb03());
    raw.extend(speedyapply());
    raw.extend(jobright());
    raw.extend(ats::parse_greenhouse_json("Figma", "figma", GREENHOUSE).unwrap());
    raw.extend(ats::parse_lever_json("Palantir", "palantir", LEVER).unwrap());
    raw.extend(ats::parse_ashby_json("Notion", "notion", ASHBY).unwrap());
    raw.extend(ats::parse_workday_json("NVIDIA", WORKDAY_BOARD, WORKDAY).unwrap());
    raw.extend(
        ats::parse_smartrecruiters_json("Bosch", "BoschGroup", SMARTRECRUITERS).unwrap(),
    );
    raw.extend(ats::parse_rippling_json("Rippling", "rippling", RIPPLING).unwrap());
    raw.extend(ats::parse_gem_json("Nominal", "nominal", GEM).unwrap());
    raw.extend(vc_boards::parse_getro_html("Accel", GETRO).unwrap().0);
    raw.extend(
        vc_boards::parse_consider_jobs_json("Sequoia", CONSIDER_JOBS)
            .unwrap()
            .0,
    );
    raw.extend(a16z());
    raw
}

fn filtered(raw: &[RawPosting]) -> Vec<Posting> {
    let filters = all_locations_filters();
    raw.iter()
        .filter_map(|r| {
            filter::filter_posting(r, &filters).map(|m| raw_to_posting(r, m, "2026-12-10"))
        })
        .collect()
}

fn scan() -> Vec<Posting> {
    let mut postings = dedupe::dedupe_cross_source(filtered(&all_raw_postings()));
    rank::sort_postings(&mut postings);
    postings
}

fn sort_key(p: &Posting) -> (std::cmp::Reverse<&str>, u8, u8, u8) {
    // ISO dates compare correctly as strings; undated ("") sorts last under `Reverse`.
    (
        std::cmp::Reverse(p.posted.as_str().max(p.updated.as_str())),
        rank::role_priority(&p.role_track, &p.title),
        p.role_tier,
        rank::season_priority(&p.seasons),
    )
}

fn by_url<'a>(postings: &'a [Posting], needle: &str) -> &'a Posting {
    let matches: Vec<_> = postings.iter().filter(|p| p.url.contains(needle)).collect();
    assert_eq!(matches.len(), 1, "expected exactly one posting for {needle}");
    matches[0]
}

#[test]
fn end_to_end_filtering_drops_out_of_scope_roles_and_respects_us_only() {
    let postings = scan();
    for p in &postings {
        let t = p.title.to_lowercase();
        for banned in ["phd", "product design", "product management", "finance", "test engineer"] {
            assert!(!t.contains(banned), "should have been filtered: {}", p.title);
        }
        assert!((1..=5).contains(&p.role_tier));
        assert!((1..=6).contains(&p.location_rank));
        assert_eq!(p.status, "new");
        assert!(!p.id.is_empty());
    }
    for abroad in ["London", "Seoul", "Vancouver", "Armenia"] {
        assert!(
            postings
                .iter()
                .any(|p| p.locations.contains(abroad) || p.url.contains(abroad)),
            "{abroad} posting was dropped with us_only=false"
        );
    }

    let us_only = FiltersConfig::default();
    let us_postings: Vec<Posting> = all_raw_postings()
        .iter()
        .filter_map(|r| {
            filter::filter_posting(r, &us_only).map(|m| raw_to_posting(r, m, "2026-12-10"))
        })
        .collect();
    assert!(!us_postings.is_empty());
    for abroad in ["London", "Seoul", "Vancouver", "Armenia"] {
        assert!(
            !us_postings.iter().any(|p| p.locations.contains(abroad)),
            "{abroad} posting should be dropped with us_only=true"
        );
    }
}

#[test]
fn end_to_end_cross_source_dedupe_merges_real_overlaps() {
    let before = filtered(&all_raw_postings());
    let after = dedupe::dedupe_cross_source(before.clone());
    assert!(after.len() <= before.len() - 3, "three known overlaps");

    // Same Workday URL, differently worded titles.
    for (needle, other) in [
        ("Software-Engineering_2618322", "applyguy"),
        ("_JR112943", "applyguy"),
        ("gh_jid=8443043", "speedyapply"),
    ] {
        let p = by_url(&after, needle);
        assert!(p.sources.contains("simplify"), "{}", p.sources);
        assert!(p.sources.contains(other), "{}", p.sources);
    }

    let mut ids: Vec<_> = after.iter().map(|p| &p.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), after.len(), "ids are unique after dedupe");

    // Running it again changes nothing.
    assert_eq!(dedupe::dedupe_cross_source(after.clone()), after);
}

#[test]
fn end_to_end_jobright_rows_have_clean_urls_and_remote_rank() {
    let postings = scan();
    let formlabs = by_url(&postings, "6b24247dd32cd76f641e643d");
    assert_eq!(formlabs.url, "https://jobright.ai/jobs/info/6b24247dd32cd76f641e643d");
    assert_eq!(formlabs.sources, "jobright");
    assert_eq!(formlabs.seasons, "Summer 2027");
    assert_eq!(formlabs.posted, "2026-12-17");
    assert!(!formlabs.remote);

    let ambarella = by_url(&postings, "6a9050fb0bd89e205d249947");
    assert!(ambarella.remote);
    assert_eq!(ambarella.location_rank, 1);
}

#[test]
fn end_to_end_sort_is_date_then_role_then_season() {
    let postings = scan();
    assert!(postings.len() > 15);
    for pair in postings.windows(2) {
        assert!(
            sort_key(&pair[0]) <= sort_key(&pair[1]),
            "out of order:\n{:?}\n{:?}",
            pair[0],
            pair[1]
        );
    }

    // Force date ties over the real rows so role and season actually decide the order.
    let mut tied = postings.clone();
    for (i, p) in tied.iter_mut().enumerate() {
        p.posted = if i % 2 == 0 { "2026-12-01" } else { "2026-11-01" }.to_string();
        p.updated = String::new();
    }
    tied.reverse();
    rank::sort_postings(&mut tied);
    for pair in tied.windows(2) {
        assert!(sort_key(&pair[0]) <= sort_key(&pair[1]), "{pair:?}");
    }
    let role = |p: &Posting| (rank::role_priority(&p.role_track, &p.title), p.role_tier);
    let season = |p: &Posting| rank::season_priority(&p.seasons);
    assert!(tied
        .windows(2)
        .any(|w| w[0].posted == w[1].posted && role(&w[0]) < role(&w[1])));
    assert!(tied.windows(2).any(|w| w[0].posted == w[1].posted
        && role(&w[0]) == role(&w[1])
        && season(&w[0]) < season(&w[1])));

    // `updated` counts when it is newer than `posted`.
    let mut bumped = tied.clone();
    let last_id = bumped.last().unwrap().id.clone();
    bumped.last_mut().unwrap().updated = "2026-12-09".to_string();
    rank::sort_postings(&mut bumped);
    assert_eq!(bumped[0].id, last_id);
}

fn outcomes(ok: &[&str], partial: &[&str], failed: &[&str]) -> Vec<SourceResult> {
    let mut results: Vec<_> = ok
        .iter()
        .map(|s| SourceResult::ok(*s, Some(200), 10, 10, 1))
        .collect();
    results.extend(partial.iter().map(|s| {
        let mut r = SourceResult::ok(*s, Some(200), 10, 10, 1);
        r.status = SourceStatus::Partial;
        r
    }));
    results.extend(
        failed
            .iter()
            .map(|s| SourceResult::failed(*s, Some(500), 1, "HTTP 500")),
    );
    results
}

fn merged_by_id(
    existing: Vec<Posting>,
    fresh: Vec<Posting>,
    results: &[SourceResult],
) -> HashMap<String, Posting> {
    let (ok, failed) = partition_source_outcomes(results);
    merge_postings(existing, fresh, &ok, &failed)
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect()
}

#[test]
fn end_to_end_user_statuses_are_sticky_across_rescans() {
    let mut first = scan();
    let applied = by_url(&first, "_JR112943").id.clone();
    let skipped = by_url(&first, "gh_jid=8443043").id.clone();
    for p in &mut first {
        if p.id == applied {
            p.status = "applied".into();
            p.notes = "sent resume, \"v2\"".into();
        } else if p.id == skipped {
            p.status = "skipped".into();
        }
    }

    // Round-trip through postings.csv like a real run.
    let dir = tempfile::tempdir().unwrap();
    storage::write_postings(dir.path(), &first).unwrap();
    let existing = storage::read_postings(dir.path()).unwrap();
    assert_eq!(existing, first);

    let sources = ["simplify", "applyguy", "speedyapply"];
    // Rescan where both rows are still listed as `new`, then one where everything vanished.
    for fresh in [scan(), Vec::new()] {
        let merged = merged_by_id(existing.clone(), fresh, &outcomes(&sources, &[], &[]));
        assert_eq!(merged[&applied].status, "applied");
        assert_eq!(merged[&applied].notes, "sent resume, \"v2\"");
        assert_eq!(merged[&skipped].status, "skipped");
    }
}

#[test]
fn end_to_end_only_healthy_sources_can_close_rows() {
    let existing = scan();
    let emerson = existing
        .iter()
        .find(|p| p.company == "Emerson Electric")
        .unwrap();
    assert_eq!(emerson.sources, "simplify");
    let only_simplify = emerson.id.clone();
    let multi = by_url(&existing, "_JR112943").id.clone();
    let lever = by_url(&existing, "jobs.lever.co/palantir").id.clone();

    // Simplify failed outright, or came back partial/drifting: nothing of its closes.
    for results in [
        outcomes(&["applyguy", "ats:Palantir"], &[], &["simplify"]),
        outcomes(&["applyguy", "ats:Palantir"], &["simplify"], &[]),
    ] {
        let merged = merged_by_id(existing.clone(), Vec::new(), &results);
        assert_eq!(merged[&only_simplify].status, "new");
        assert_eq!(
            merged[&multi].status, "new",
            "one of its two sources is unhealthy"
        );
        assert_eq!(merged[&lever].status, "closed", "its only source was healthy");
    }

    // A source that did not run at all closes nothing either.
    let merged = merged_by_id(existing.clone(), Vec::new(), &[]);
    assert!(merged.values().all(|p| p.status == "new"));
    assert_eq!(merged.len(), existing.len());

    // Every source healthy and empty: all rows close, none are deleted.
    let merged = merged_by_id(
        existing.clone(),
        Vec::new(),
        &outcomes(&["simplify", "applyguy"], &[], &[]),
    );
    assert_eq!(merged[&only_simplify].status, "closed");
    assert_eq!(merged[&multi].status, "closed");
    assert_eq!(merged.len(), existing.len());

    // A closed role that reappears is reopened and keeps its original `first_seen`.
    let closed: Vec<Posting> = merged.into_values().collect();
    let mut fresh = scan();
    for p in &mut fresh {
        p.first_seen = "2026-12-20".into();
    }
    let reopened = merged_by_id(closed, fresh, &outcomes(&["simplify", "applyguy"], &[], &[]));
    assert_eq!(reopened[&multi].status, "new");
    assert_eq!(reopened[&multi].first_seen, "2026-12-10");
}
