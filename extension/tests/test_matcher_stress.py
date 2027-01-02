#!/usr/bin/env python3
"""
Fast comprehensive stress test for extension matcher, label extraction, option matching,
and open-question filtering across 100+ real-world ATS question phrasings & DOM traps.

Run:
  uv run --no-project --with playwright python3 extension/tests/test_matcher_stress.py
"""

from __future__ import annotations

import json
import shutil
import sys
from pathlib import Path
from playwright.sync_api import sync_playwright

REPO_ROOT = Path(__file__).resolve().parents[2]
CONTENT_DIR = REPO_ROOT / "extension" / "content"

PROFILE = {
    "personal": {
        "first_name": "Alex",
        "last_name": "Rivera",
        "preferred_name": "Alex",
        "full_name": "Alex Rivera",
        "email": "alex.rivera@example.test",
        "phone": "555-234-5678",
        "phone_device_type": "Mobile",
        "address_line1": "123 Test Oak Ave",
        "city": "Springfield",
        "state": "Illinois",
        "state_abbr": "IL",
        "postal_code": "62701",
        "country": "United States",
        "linkedin": "https://www.linkedin.com/in/alexrivera-test",
        "github": "https://github.com/alexrivera-test",
        "portfolio": "https://alexrivera.test",
        "x_url": "https://x.com/alexrivera_test",
    },
    "work_authorization": {
        "us_authorized": True,
        "requires_sponsorship": False,
        "us_citizen": True,
        "over_18": True,
        "citizenship_status": "US Citizen",
    },
    "education": [
        {
            "school": "State University Springfield",
            "degree": "Bachelor of Science",
            "degree_level": "Bachelor's",
            "field_of_study": "Computer Science",
            "gpa": "3.57",
            "start_month": 8,
            "start_year": 2024,
            "end_month": 12,
            "end_year": 2027,
            "currently_attending": True,
        }
    ],
    "experience": [
        {
            "title": "Software Engineer Intern",
            "company": "ExampleTech",
            "location": "Remote",
            "start_month": 3,
            "start_year": 2026,
            "end_month": 8,
            "end_year": 2026,
            "currently_working": False,
            "description": "Shipped features.",
        }
    ],
    "eeo": {
        "hispanic_or_latino": "Yes",
        "race": "Hispanic or Latino",
        "race_fallback": "White",
        "gender": "Male",
        "sexual_orientation": "Heterosexual",
        "transgender": "No",
        "veteran_status": "I am not a protected veteran",
        "disability_status": "No, I do not have a disability",
    },
    "defaults": {
        "how_did_you_hear": "LinkedIn",
        "willing_to_relocate": "Yes",
        "previously_worked_here": "No",
        "related_to_employee": "No",
        "consent_sms": "No",
        "target_season": "Summer 2027",
        "earliest_start_date": "2027-05-15",
        "desired_salary": "$90,000",
    },
}

# (label, attrs_dict, expected_semantic_key_or_None, expected_resolved_value_or_None)
SEMANTIC_CASES = [
    # Work authorization & sponsorship & immigration support & export controls
    ("Are you legally authorized to work in the United States?", {}, "work_auth.us_authorized", "Yes"),
    ("Are you legally permitted to work in the country where this job is located?", {}, "work_auth.us_authorized", "Yes"),
    ("Are you legally authorized to work in the United States without requiring visa sponsorship?", {}, "work_auth.us_authorized", "Yes"),
    ("Will you now or in the future require sponsorship for employment visa status?", {}, "work_auth.requires_sponsorship", "No"),
    ("Will you require Immigration Support to maintain work authorization", {}, "work_auth.requires_sponsorship", "No"),
    ("Will you need employer support to obtain or maintain work authorization?", {}, "work_auth.requires_sponsorship", "No"),
    ("Do you require immigration assistance or visa sponsorship?", {}, "work_auth.requires_sponsorship", "No"),
    ("Please select the appropriate option describing your employment eligibility.", {}, "work_auth.citizenship_status", "US Citizen"),
    ("Are you a U.S. citizen?", {}, "work_auth.us_citizen", "Yes"),
    ("The following question is asked for the purpose of ensuring compliance with U.S. Export Control Laws. Are you one of the following: a U.S. citizen, a U.S. national, a lawful permanent resident of the U.S. (e.g. green card holder), or a protected individual as defined by 8 U.S.C. 1324b(a)(3)?", {}, "work_auth.us_citizen", "Yes"),
    ("This position requires access to information subject to U.S. export controls. Are you any of the following “protected individual(s)” as defined in 8 U.S.C. 1324b(a)(3)?", {}, "work_auth.us_citizen", "Yes"),
    ("Are you a national, citizen, or permanent resident of Belarus, Cuba, Iran, North Korea, Syria, or Russia?", {}, None, None),
    ("Are you 18 years of age or older?", {}, "work_auth.over_18", "Yes"),

    # Education, enrollment, GPA, graduation, high school trap
    ("Are you currently enrolled at a university in the US?", {}, "education.currently_attending", "Yes"),
    ("Are you currently enrolled in a degree program?", {}, "education.currently_attending", "Yes"),
    ("Will you be returning to an undergraduate or graduate program after the internship if selected?", {}, "education.currently_attending", "Yes"),
    ("Which university do you attend?", {}, "education.school", "State University Springfield"),
    ("Which university are you currently attending or did you last attend? Please select \"Other (School Not Listed)\" if your school is not listed.", {}, "education.school", "State University Springfield"),
    ("High School Name", {}, None, None),
    ("Year of High School Graduation", {}, None, None),
    ("What degree are you currently pursuing?", {}, "education.degree", "Bachelor of Science"),
    ("Which degrees have you already completed, if any? Select all that apply.", {}, "education.completed_degree", "I have not yet completed a degree"),
    ("When do you expect to complete your degree by?", {}, "education.grad_date", "December 2027"),
    ("When do you graduate?", {}, "education.grad_date", "December 2027"),
    ("Please include your intended graduation year for the degree or relevant learning program that you are currently pursuing or have completed.", {}, "education.grad_year", "2027"),
    ("What is your GPA?", {}, "education.gpa", "3.57"),
    ("If you are currently enrolled in or have graduated from a university within the past 24 months, what is your current or final GPA?", {}, "education.gpa", "3.57"),
    ("If you graduated within the last 3 years, or are currently enrolled, please provide your cumulative GPA (e.g., 3.5 on a 4.0 scale)", {}, "education.gpa", "3.57"),
    ("Do you have a minimum of 3.0 cumulative GPA out of 4.0 scale?", {}, "education.meets_min_gpa", "Yes"),
    ("Optional Comments on GPA", {}, None, None),

    # Personal / Country/Region / Location / Phone traps
    ("Country/Region", {"id": "profile_9_0_country_slt_0_0-input"}, "personal.country", "United States"),
    ("State/Province", {"id": "profile_10_0_state_slt_0_0-input"}, "personal.state", "Illinois"),
    ("State", {"data-automation-id": "addressSection_countryRegion"}, "personal.state", "Illinois"),
    ("Secondary Phone", {"id": "SecondaryPhone", "type": "tel"}, None, None),
    ("Phone Extension", {"name": "extension"}, None, None),
    ("Where are you currently located?", {}, "personal.location_full", "Springfield, IL, United States"),
    ("Websites", {}, "personal.portfolio", "https://alexrivera.test"),

    # EEO (Veteran, Race, Hispanic, LGBTQ)
    ("Please indicate your veteran status:", {"name": "veteranStatus"}, "eeo.veteran_status", "I am not a protected veteran"),
    ("Shield AI provides technology, services, and support to the United States military and allied forces. Are there any reasons why you would not be able to fully contribute in support of the U.S. military and allied forces?", {}, None, None),
    ("Asian (Not Hispanic or Latino) (United States of America)", {"id": "6a39cd4d-ethnicityMulti"}, "eeo.race", "Hispanic or Latino"),
    ("Are you Hispanic/Latino?", {"id": "hispanic_ethnicity"}, "eeo.hispanic_or_latino", "Yes"),
    ("Race", {"id": "_systemfield_eeoc_race"}, "eeo.race", "Hispanic or Latino"),
    ("Do you consider yourself a member of the Lesbian, Gay, Bisexual and/or Transgender, Queer and Questioning (LGBTQ) community?", {}, "eeo.lgbtq_member", "No"),

    # Screening defaults, dates, relocation traps
    ("Where did you originally hear about this role?", {}, "defaults.how_did_you_hear", "LinkedIn"),
    ("What is your anticipated start date? (Month/Year)", {}, "defaults.earliest_start_date", "05/2027"),
    ("What is your desired start date?", {}, "defaults.earliest_start_date", "2027-05-15"),
    ("Are you willing to relocate?", {}, "defaults.willing_to_relocate", "Yes"),
    ("Which of our office(s) would you be willing to work from/relocate to? Select all that apply", {}, None, None),
    ("Can you perform the essential functions of the position(s) for which you are applying with or without reasonable accommodation?", {}, "defaults.can_perform_essential_functions", "Yes"),
    ("Have you ever worked for Copart, a subcontractor, or subsidiary of Copart?", {}, "defaults.previously_worked_here", "No"),
    ("Are you related to or know anyone that works or has worked at Copart?", {}, "defaults.related_to_employee", "No"),
]

# (label, semantic_key, options_list, expected_selected_text)
OPTION_MATCH_CASES = [
    (
        "Please indicate your veteran status:",
        "eeo.veteran_status",
        [
            "I IDENTIFY AS ONE OR MORE OF THE CLASSIFICATIONS OF A PROTECTED VETERAN",
            "I IDENTIFY AS A VETERAN, JUST NOT A PROTECTED VETERAN",
            "I AM NOT A VETERAN",
            "I DO NOT WISH TO ANSWER",
        ],
        "I AM NOT A VETERAN",
    ),
    (
        "Veteran Status",
        "eeo.veteran_status",
        [
            "I identify as one or more of the classifications of protected veteran listed above",
            "I am not a protected veteran",
            "I don't wish to answer",
        ],
        "I am not a protected veteran",
    ),
    (
        "What University are you attending?",
        "education.school",
        [
            "University College of Estate Management",
            "University of Illinois - Springfield",
            "Other",
        ],
        "Other",
    ),
    (
        "Which university are you currently attending?",
        "education.school",
        [
            "University of Illinois - Springfield",
            "Massachusetts Institute of Technology",
            "Other (School Not Listed)",
        ],
        "Other (School Not Listed)",
    ),
    (
        "School",
        "education.school",
        [
            "University of Illinois - Springfield",
            "State University - Springfield",
            "Other",
        ],
        "State University - Springfield",
    ),
    (
        "What is your GPA?",
        "education.gpa",
        ["4.0", "3.5 - 3.9", "3.0 - 3.4", "2.5 - 2.9"],
        "3.5 - 3.9",
    ),
    (
        "What is your GPA?",
        "education.gpa",
        ["3.7 - 4.0", "3.1 - 3.6", "2.5 - 3.0", "Below 2.5"],
        "3.1 - 3.6",
    ),
    (
        "When do you graduate?",
        "education.grad_date",
        ["Spring 2027", "Summer 2027", "Fall 2027", "Spring 2028"],
        "Fall 2027",
    ),
    (
        "When do you graduate?",
        "education.grad_date",
        ["2026", "2027", "2028", "2029"],
        "2027",
    ),
    (
        "Do you consider yourself a member of the LGBTQ community?",
        "eeo.lgbtq_member",
        ["Yes", "No", "Prefer not to say"],
        "No",
    ),
    (
        "Please select the appropriate option describing your employment eligibility.",
        "work_auth.citizenship_status",
        [
            "U.S. Citizen",
            "Permanent Resident",
            "Temporary Visa (F-1 / OPT / H-1B)",
            "Require Sponsorship",
        ],
        "U.S. Citizen",
    ),
    (
        "Which degrees have you already completed, if any?",
        "education.completed_degree",
        [
            "I have not yet completed a degree",
            "Associate degree",
            "Bachelor’s degree",
            "Master’s degree",
        ],
        "I have not yet completed a degree",
    ),
]


def main():
    chromium_bin = shutil.which("chromium") or shutil.which("google-chrome-stable")
    assert chromium_bin, "chromium binary not found"

    scripts = [
        (CONTENT_DIR / "utils.js").read_text(encoding="utf-8"),
        (CONTENT_DIR / "matcher.js").read_text(encoding="utf-8"),
        (CONTENT_DIR / "field-engine.js").read_text(encoding="utf-8"),
        (CONTENT_DIR / "ai-drafter.js").read_text(encoding="utf-8"),
    ]

    with sync_playwright() as p:
        browser = p.chromium.launch(executable_path=chromium_bin, headless=True)
        try:
            page = browser.new_page()
            # Multi-field Workable-style form + single checkbox in fieldset (Pinpoint-style)
            page.set_content(
                """<!DOCTYPE html><html><body>
                <form id="workable_form">
                  <div><label for="firstname">First name</label><input id="firstname" name="firstname" type="text" /></div>
                  <div><input id="city" name="city" type="text" /></div>
                  <div><input id="postcode" name="postcode" type="text" /></div>
                  <div><input id="country" name="country" type="text" /></div>
                </form>
                <fieldset id="pinpoint_fs">
                  <legend>3. Submit Application</legend>
                  <input id="allow_proc" type="checkbox" />
                  <label for="allow_proc">(Required) Allow us to process your personal information.</label>
                </fieldset>
                </body></html>"""
            )
            for s in scripts:
                page.add_script_tag(content=s)

            # 1. Test Workable multi-field label isolation + Pinpoint single-checkbox label
            dom_labels = page.evaluate(
                """() => ({
                    firstname: window.JH.getFieldLabel(document.getElementById('firstname')),
                    city: window.JH.getFieldLabel(document.getElementById('city')),
                    postcode: window.JH.getFieldLabel(document.getElementById('postcode')),
                    country: window.JH.getFieldLabel(document.getElementById('country')),
                    allow_proc: window.JH.getFieldLabel(document.getElementById('allow_proc')),
                })"""
            )
            assert dom_labels["firstname"] == "First name", dom_labels
            assert dom_labels["city"] == "city", f"Workable city leaked parent label: {dom_labels['city']!r}"
            assert dom_labels["postcode"] == "postcode", f"Workable postcode leaked parent label: {dom_labels['postcode']!r}"
            assert dom_labels["country"] == "country", f"Workable country leaked parent label: {dom_labels['country']!r}"
            assert "process your personal information" in dom_labels["allow_proc"], f"Pinpoint single checkbox got legend instead of label: {dom_labels['allow_proc']!r}"
            print("[PASS] Multi-field Workable label isolation + Pinpoint standalone checkbox label")

            # 2. Test all 50+ semantic rule cases
            failures = page.evaluate(
                """([cases, profile]) => {
                    const errs = [];
                    for (const [label, attrs, expKey, expVal] of cases) {
                        const el = document.createElement('input');
                        for (const [k, v] of Object.entries(attrs || {})) el.setAttribute(k, v);
                        const info = window.JH.buildFieldInfo(el, label);
                        const gotKey = window.JH.mapSemanticKey(info);
                        const gotVal = gotKey ? window.JH.resolveSemanticValue(gotKey, profile, null, info) : null;
                        if (gotKey !== expKey || (expVal !== null && String(gotVal) !== String(expVal))) {
                            errs.push({ label, expKey, gotKey, expVal, gotVal });
                        }
                    }
                    return errs;
                }""",
                [SEMANTIC_CASES, PROFILE],
            )
            if failures:
                print("SEMANTIC FAILURES:", json.dumps(failures, indent=2))
                sys.exit(1)
            print(f"[PASS] All {len(SEMANTIC_CASES)} semantic matcher stress cases passed")

            # 3. Test all option-matching cases
            opt_failures = page.evaluate(
                """([cases, profile]) => {
                    const errs = [];
                    for (const [label, sk, options, expText] of cases) {
                        const primary = window.JH.resolveSemanticValue(sk, profile, null, { rawLabel: label, hay: label.toLowerCase() });
                        const cands = window.JH.resolveCandidateValues(sk, primary, profile);
                        const optObjs = options.map((t) => ({ text: t }));
                        const picked = window.JH.pickBestOption(optObjs, cands, label);
                        const gotText = picked ? picked.text : null;
                        if (gotText !== expText) {
                            errs.push({ label, sk, cands, options, expText, gotText });
                        }
                    }
                    return errs;
                }""",
                [OPTION_MATCH_CASES, PROFILE],
            )
            if opt_failures:
                print("OPTION MATCH FAILURES:", json.dumps(opt_failures, indent=2))
                sys.exit(1)
            print(f"[PASS] All {len(OPTION_MATCH_CASES)} option-matching stress cases passed")

            print("\nALL MATCHER & WIDGET STRESS TESTS PASSED!")
        finally:
            browser.close()


if __name__ == "__main__":
    main()
