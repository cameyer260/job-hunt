//! Simplify CSV import against the synthetic export in `tests/fixtures/`.
//! Everything runs inside a `TempDir`; no real user data is read or written.

use job_hunt::models::{Application, Posting};
use job_hunt::pipeline::simplify_import::{find_newest_simplify_csv, import_simplify_csv};
use job_hunt::storage::{
    read_applications, read_postings, write_applications, write_postings, APPLICATIONS_FILE,
    POSTINGS_FILE,
};
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

const EXPORT: &str = include_str!("fixtures/simplify_tracked_jobs.csv");

/// `(temp root, export path in a fake downloads dir, empty data dir)`.
fn setup() -> (TempDir, PathBuf, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let downloads = tmp.path().join("downloads");
    let data = tmp.path().join("data");
    fs::create_dir_all(&downloads).unwrap();
    fs::create_dir_all(&data).unwrap();
    let export = downloads.join("Simplify_Tracked_Jobs_2026-12-09 (1).csv");
    fs::write(&export, EXPORT).unwrap();
    (tmp, export, data)
}

fn companies(apps: &[Application]) -> Vec<&str> {
    apps.iter().map(|a| a.company.as_str()).collect()
}

fn posting(id: &str, company: &str, title: &str, url: &str) -> Posting {
    Posting {
        id: id.into(),
        company: company.into(),
        title: title.into(),
        url: url.into(),
        ..Default::default()
    }
}

#[test]
fn imports_every_submitted_row_with_mapped_columns() {
    let (_tmp, export, data) = setup();
    assert_eq!(
        find_newest_simplify_csv(export.parent().unwrap()),
        Some(export.clone())
    );

    let summary = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(summary.total_rows, 7);
    assert_eq!(summary.added_applications, 6);
    assert_eq!(summary.skipped_duplicates, 0);

    let apps = read_applications(&data).unwrap();
    assert_eq!(
        companies(&apps),
        [
            "Acme Robotics",
            "Globex, Inc.",
            "Initech",
            "Umbrella Labs",
            "Stark Industries",
            "Wayne Tech",
        ]
    );
    assert_eq!(
        apps[1],
        Application {
            company: "Globex, Inc.".into(),
            role: "Backend Engineer Intern, Platform".into(),
            location: "New York, NY".into(),
            date_applied: "2026-11-02".into(),
            current_status: "In Review".into(),
            last_update_date: "2026-11-09".into(),
            next_step_or_deadline: String::new(),
            sources: "Simplify".into(),
            job_url: "https://simplify.jobs/jobs/click/00000000-0000-4000-8000-000000000002".into(),
            notes: "Referral, said \"apply early\"".into(),
        }
    );
    assert_eq!(apps[0].current_status, "Applied");
    assert_eq!(apps[2].current_status, "Rejected");
    assert_eq!(apps[4].notes, "Line one\nLine two");

    let written = fs::read_to_string(data.join(APPLICATIONS_FILE)).unwrap();
    assert!(written.starts_with(
        "Company,Role,Location,Date Applied,Current Status,Last Update Date,Next Step / Deadline,Source(s),Job URL,Notes\n"
    ));
    assert_eq!(
        fs::read_to_string(&export).unwrap(),
        EXPORT,
        "the export itself is never modified"
    );
}

#[test]
fn saved_rows_are_not_applications() {
    let (_tmp, export, data) = setup();
    import_simplify_csv(&export, &data).unwrap();
    let apps = read_applications(&data).unwrap();
    assert!(!companies(&apps).contains(&"Hooli"));
}

#[test]
fn shared_placeholder_url_does_not_conflate_companies() {
    let (_tmp, export, data) = setup();
    // An existing, unrelated application that also carries the placeholder URL.
    write_applications(
        &data,
        &[Application {
            company: "Soylent".into(),
            role: "Software Engineer Intern".into(),
            job_url: "https://example.com/".into(),
            ..Default::default()
        }],
    )
    .unwrap();

    let summary = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(summary.added_applications, 6);
    let apps = read_applications(&data).unwrap();
    for name in ["Soylent", "Initech", "Umbrella Labs"] {
        assert!(companies(&apps).contains(&name), "{name} missing");
    }
}

#[test]
fn second_run_adds_nothing_and_leaves_the_file_byte_identical() {
    let (_tmp, export, data) = setup();
    import_simplify_csv(&export, &data).unwrap();
    let after_first = fs::read(data.join(APPLICATIONS_FILE)).unwrap();

    let second = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(second.added_applications, 0);
    assert_eq!(second.skipped_duplicates, 6);
    assert_eq!(second.marked_postings_applied, 0);
    assert_eq!(fs::read(data.join(APPLICATIONS_FILE)).unwrap(), after_first);
}

#[test]
fn existing_notes_and_statuses_are_left_untouched() {
    let (_tmp, export, data) = setup();
    let existing = vec![
        // Same job as export row 1, since edited by hand.
        Application {
            company: "Acme Robotics".into(),
            role: "Software Engineer Intern".into(),
            location: "SF (onsite)".into(),
            date_applied: "2026-10-28".into(),
            current_status: "Interviewing".into(),
            last_update_date: "2026-12-01".into(),
            next_step_or_deadline: "Final round, 12/15".into(),
            sources: "Referral".into(),
            job_url: "https://job-boards.greenhouse.io/acmerobotics/jobs/1000001".into(),
            notes: "Ask about \"team match\"\nbring portfolio".into(),
        },
        // Not in the export at all.
        Application {
            company: "Cyberdyne".into(),
            role: "Systems Intern".into(),
            current_status: "Offer".into(),
            notes: "keep me".into(),
            ..Default::default()
        },
    ];
    write_applications(&data, &existing).unwrap();

    let first = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(first.added_applications, 5);
    assert_eq!(first.skipped_duplicates, 1);
    let second = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(second.added_applications, 0);

    let apps = read_applications(&data).unwrap();
    assert_eq!(apps.len(), 7);
    assert_eq!(apps[..2], existing[..]);
}

#[test]
fn matching_postings_are_marked_applied_once() {
    let (_tmp, export, data) = setup();
    write_postings(
        &data,
        &[
            // URL match despite a different title and tracking parameters.
            posting(
                "by-url",
                "Acme",
                "SWE Intern, Robotics",
                "https://boards.greenhouse.io/acmerobotics/jobs/1000001?gh_src=abc",
            ),
            // Company + title match; Simplify only had a redirect link.
            posting(
                "by-title",
                "Globex",
                "Backend Engineer Intern, Platform",
                "https://jobs.lever.co/globex/abc",
            ),
            // Only bookmarked in Simplify.
            posting(
                "saved",
                "Hooli",
                "Data Engineer Intern",
                "https://jobs.lever.co/hooli/00000000-0000-4000-8000-000000000005",
            ),
            // Shares nothing but the placeholder URL.
            posting(
                "placeholder",
                "Soylent",
                "Software Engineer Intern",
                "https://example.com/",
            ),
            // Same company, different role.
            posting(
                "other-role",
                "Stark Industries",
                "Security Engineer Intern",
                "https://jobs.ashbyhq.com/starkindustries/different",
            ),
        ],
    )
    .unwrap();

    let first = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(first.marked_postings_applied, 2);
    let statuses: Vec<(String, String)> = read_postings(&data)
        .unwrap()
        .into_iter()
        .map(|p| (p.id, p.status))
        .collect();
    let expected = [
        ("by-url", "applied"),
        ("by-title", "applied"),
        ("saved", "new"),
        ("placeholder", "new"),
        ("other-role", "new"),
    ];
    assert_eq!(
        statuses,
        expected.map(|(id, s)| (id.to_string(), s.to_string()))
    );

    let after_first = fs::read(data.join(POSTINGS_FILE)).unwrap();
    let second = import_simplify_csv(&export, &data).unwrap();
    assert_eq!(second.marked_postings_applied, 0);
    assert_eq!(fs::read(data.join(POSTINGS_FILE)).unwrap(), after_first);
}
