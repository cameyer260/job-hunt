//! Role/track, level/degree, season, and optional US-only location filtering for postings.

use crate::ai::decisions::{DecisionClient, DecisionError, DecisionQuestion};
use crate::config::FiltersConfig;
use crate::models::{Posting, RawPosting};
use crate::pipeline::normalize::{detect_remote, expand_title_aliases};
use crate::pipeline::run_decision_batch;
use crate::storage::{read_json_or_default, write_json_atomic};
use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// High-level role track used for UI toggles and resume tailoring.
///
/// Scans keep the four [`DEFAULT_TRACKS`] unless `settings.enabled_tracks` opts into the
/// others ([`filter_posting_with_tracks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoleTrack {
    /// Traditional SWE / Full Stack / Backend / Frontend / Mobile / AI Eng / general software,
    /// plus any title that says Software Engineer / Developer, even for cloud or infrastructure
    /// teams, and Implementation / Integration Engineer titles.
    Swe,
    /// Forward Deployed Engineer (FDE) only.
    Fde,
    /// Sales Engineer / Solutions Engineer / Solutions Architect / Pre-Sales / Customer Engineer.
    Solutions,
    /// Cloud / DevOps / SRE / Infrastructure / Platform / Data Center Ops titles that do not
    /// say Software Engineer / Developer.
    CloudDevops,
    /// Cybersecurity / Security Engineer / AppSec / InfoSec / SOC Analyst / GRC.
    Cybersecurity,
    /// Enterprise Systems / Integration (SAP, Salesforce, Workday, Oracle, ServiceNow, ERP).
    Enterprise,
    /// Data Engineer / Analytics Engineer / Data Platform / Pipelines / Warehouse.
    DataEng,
}

impl RoleTrack {
    pub const fn as_str(self) -> &'static str {
        match self {
            RoleTrack::Swe => "swe",
            RoleTrack::Fde => "fde",
            RoleTrack::Solutions => "solutions",
            RoleTrack::CloudDevops => "cloud_devops",
            RoleTrack::Cybersecurity => "cybersecurity",
            RoleTrack::Enterprise => "enterprise",
            RoleTrack::DataEng => "data_eng",
        }
    }

    pub const ALL: [RoleTrack; 7] = [
        RoleTrack::Swe,
        RoleTrack::Fde,
        RoleTrack::CloudDevops,
        RoleTrack::Cybersecurity,
        RoleTrack::DataEng,
        RoleTrack::Solutions,
        RoleTrack::Enterprise,
    ];

    /// Parse a track key such as `cloud_devops`, accepting a few loose spellings
    /// (`cloud`, `devops`, `security`, `data`, `sales`, ...). Case and `-`/space are ignored.
    pub fn from_key(key: &str) -> Option<RoleTrack> {
        let key = key
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' ', '/'], "_");
        Some(match key.as_str() {
            "swe" | "software" | "software_engineering" => RoleTrack::Swe,
            "fde" | "forward_deployed" => RoleTrack::Fde,
            "cloud_devops" | "cloud" | "devops" | "sre" | "infra" | "infrastructure"
            | "cloud_devops_sre" => RoleTrack::CloudDevops,
            "cybersecurity" | "cyber" | "security" => RoleTrack::Cybersecurity,
            "data_eng" | "data" | "data_engineering" => RoleTrack::DataEng,
            "solutions" | "sales_engineering" | "solutions_engineering" => RoleTrack::Solutions,
            "enterprise" | "enterprise_systems" => RoleTrack::Enterprise,
            _ => return None,
        })
    }

    /// Sort priority for the postings table: SWE and FDE first, then Cloud / DevOps, then
    /// Cybersecurity, then the opt-in tracks.
    pub const fn priority(self) -> u8 {
        match self {
            RoleTrack::Swe | RoleTrack::Fde => 1,
            RoleTrack::CloudDevops => 2,
            RoleTrack::Cybersecurity => 3,
            RoleTrack::DataEng | RoleTrack::Solutions | RoleTrack::Enterprise => 4,
        }
    }

    /// Default `role_tier` for a posting moved onto this track by a tie-breaker.
    const fn default_tier(self) -> u8 {
        match self {
            RoleTrack::Swe => 1,
            RoleTrack::Fde | RoleTrack::Solutions => 3,
            RoleTrack::CloudDevops | RoleTrack::Cybersecurity | RoleTrack::Enterprise => 4,
            RoleTrack::DataEng => 5,
        }
    }
}

/// Tracks a scan keeps when `settings.enabled_tracks` is unset or names no known track.
pub const DEFAULT_TRACKS: [RoleTrack; 4] = [
    RoleTrack::Swe,
    RoleTrack::Fde,
    RoleTrack::CloudDevops,
    RoleTrack::Cybersecurity,
];

/// The known tracks named in `enabled_tracks` (see [`RoleTrack::from_key`]); unknown keys are
/// ignored, and a list with no known track gives [`DEFAULT_TRACKS`].
pub fn enabled_role_tracks(enabled_tracks: &[String]) -> Vec<RoleTrack> {
    let mut tracks: Vec<RoleTrack> = Vec::new();
    for track in enabled_tracks.iter().filter_map(|k| RoleTrack::from_key(k)) {
        if !tracks.contains(&track) {
            tracks.push(track);
        }
    }
    if tracks.is_empty() {
        DEFAULT_TRACKS.to_vec()
    } else {
        tracks
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredPostingMeta {
    pub role_tier: u8,
    pub role_track: RoleTrack,
    pub normalized_seasons: Vec<String>,
    pub remote: bool,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex must compile")
}

/// Full posting filter: active + visible, intern level & undergrad-friendly degree, one of the
/// four [`DEFAULT_TRACKS`] (SWE, FDE, Cloud / DevOps, Cybersecurity), Summer/Fall 2027 (or
/// recent seasonless), and US-only location when enabled.
pub fn filter_posting(raw: &RawPosting, filters: &FiltersConfig) -> Option<FilteredPostingMeta> {
    filter_posting_for(raw, filters, &DEFAULT_TRACKS)
}

/// [`filter_posting`] keeping the tracks named in `enabled_tracks` (`swe`, `fde`,
/// `cloud_devops`, `cybersecurity`, and the opt-in `data_eng`, `solutions`, `enterprise`).
/// A list with no known track keeps the four defaults.
pub fn filter_posting_with_tracks(
    raw: &RawPosting,
    filters: &FiltersConfig,
    enabled_tracks: &[String],
) -> Option<FilteredPostingMeta> {
    filter_posting_for(raw, filters, &enabled_role_tracks(enabled_tracks))
}

fn filter_posting_for(
    raw: &RawPosting,
    filters: &FiltersConfig,
    tracks: &[RoleTrack],
) -> Option<FilteredPostingMeta> {
    if !raw.active || !raw.is_visible {
        return None;
    }
    if raw.company.trim().is_empty() || raw.title.trim().is_empty() {
        return None;
    }
    if filters.us_only && !passes_us_locations(&raw.locations) {
        return None;
    }
    if !passes_level_and_degree(&raw.title, &raw.degrees, raw.source_is_internship) {
        return None;
    }
    let (role_tier, role_track) = classify_role(&raw.title, raw.category.as_deref())?;
    if !tracks.contains(&role_track) {
        return None;
    }
    let normalized_seasons = filter_seasons(
        &raw.seasons,
        &raw.title,
        raw.posted,
        raw.updated,
        filters.seasonless_cutoff_date(),
    )?;
    let remote = detect_remote(&raw.locations, &raw.title, raw.remote);
    Some(FilteredPostingMeta {
        role_tier,
        role_track,
        normalized_seasons,
        remote,
    })
}

// ---------------------------------------------------------------------------
// Role / track
// ---------------------------------------------------------------------------

/// QA / test-only roles: dropped even when the title says "Software Engineer"
/// (e.g. "Software Engineer in Test", "Software Test Engineer", "SDET").
static QA_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(qa|qe|quality assurance|sdet|in test|software test(ing)?|test (engineer|engineering|developer|automation|analyst|intern|technician)|testing (engineer|intern)|tester|quality engineer(ing)?)\b",
    )
});

/// IT-helpdesk / desktop-support roles that are never target engineering or infrastructure roles.
static IT_HARD_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(it (support|help ?desk|technician|services|specialist)|help ?desk|service desk|desktop support)\b",
    )
});

/// Core SWE titles: the strongest override for role-noun exclusions and for the Hardware / Product /
/// Quant category gates. Forward Deployed Engineer titles ([`FDE_ROLE`]) count too.
static EXPLICIT_CORE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(software (engineer|engineering|developer|development)|full stack|programmer|(application|applications|app) (developer|development|programmer|engineer)|member of technical staff)\b",
    )
});

/// Titles that name software engineering outright. They stay on the SWE track even for cloud,
/// infrastructure, DevOps, platform, distributed-systems, data or AI teams; only Forward Deployed
/// and named security tracks take precedence.
static EXPLICIT_SWE_TRACK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(software (engineer|engineering|developer|development)|programmer|(application|applications|app) (developer|programmer)|member of technical staff)\b",
    )
});

/// "Software Consultant Intern": a broad title kept on the SWE track (see
/// [`is_ambiguous_role_title`]).
static SOFTWARE_CONSULTANT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bsoftware consult(ant|ants|ing)\b"));

/// Explicit SWE-family signals that override soft domain exclusion lists
/// ("Software Engineer Intern, Machine Learning" stays; "Machine Learning Engineer" goes).
static EXPLICIT_KEEP: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(software (engineer|engineering|developer|development|intern|internship|co op|coop)|full stack|forward deployed|programmer|backend|frontend|infra|infrastructure|devops|devsecops|site reliability|security (engineer|engineering|software)|application security|appsec|data (engineer|engineering)|analytics engineer(ing)?|business intelligence engineer(ing)?|bi engineer(ing)?|platform (engineer|engineering)|ai (software |product )?engineer(ing)?|ai (developer|development)|applied ai|gen ?ai engineer|generative ai engineer|llms? engineer|web (design )?(developer|development|engineer)|ux engineer(ing)?)\b",
    )
});

/// Pure research / scientist roles: only overridden by core SWE titles.
static RESEARCH_ROLE_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(researchers?|research (intern|internship|assistant|associate|scientist|engineer|fellow)|scientists?|statistician)\b",
    )
});

/// Non-engineering role nouns (Analyst, Designer, Manager, Consultant, Technician, ...).
/// Overridden by core SWE, bank tech analyst programs, or specific non-SWE target tracks
/// (e.g. SOC Analyst, GRC Analyst, SAP/Workday Consultant, Data Center Technician).
static ROLE_NOUN_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(analysts?|designers?|managers?|assistants?|technicians?|recruiters?|accountants?|traders?|consultants?|writers?|editors?|tutors?|teachers?|instructors?|artists?|animators?|clerks?|receptionists?|paralegals?|counsel|actuary|economists?|pharmacists?|nurses?|operators?)\b",
    )
});

/// Role nouns that are never overridden even by non-SWE target tracks (e.g. "Salesforce Recruiter").
static HARD_NON_TECH_NOUN: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(designers?|managers?|assistants?|recruiters?|accountants?|traders?|writers?|editors?|tutors?|teachers?|instructors?|artists?|animators?|clerks?|receptionists?|paralegals?|counsel|actuary|economists?|pharmacists?|nurses?)\b",
    )
});

/// Non-technical business functions that stay dropped even if a vendor name like Salesforce,
/// Workday, SAP, or Oracle appears in the title.
static HARD_NON_TECH_FUNCTION: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(marketing|hr|human resources|people (ops|operations|team)|recruit(ing|ment)|legal|product manag(er|ement)|product owner|associate product|apm|program manag(er|ement)|technical program|tpm|project manag(er|ement)|(product|ux|ui|graphic|visual|interaction|industrial|game|motion|brand) design|design intern|public relations|communications?|sales (rep|representative|development|enablement|operations|strategy|and trading)|account (manager|executive)|finance intern|financial analyst)\b",
    )
});

/// Bank-style technology analyst programs are SWE internships
/// ("Technology Summer Analyst - Application Development", "Engineering Summer Analyst").
static TECH_ANALYST: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(technology (summer |placement )?analyst|(engineering|technology|software) summer analyst|summer analyst\b.*\b(technology|engineering|application development|software)|analyst\b.*\b(application development|software (engineering|development)))\b",
    )
});

/// Domain exclusions (overridden by `EXPLICIT_KEEP` or matching target non-SWE tracks).
static ML_RESEARCH_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(machine learning|deep learning|nlp|natural language|computer vision|reinforcement learning|perception|mlops|research|data science|applied science|quant(itative)? (research(er)?|trad(er|ing)|analyst|strategist)|trading|statistics)\b",
    )
});

static IT_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(^it\b|\b(it (intern|internship|analyst|operations)|tech(nical)? support|support (engineer|specialist|technician|analyst|intern)|customer support|information technology|information systems|database administrator|dba)\b)",
    )
});

static HARDWARE_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(hardware|mechanical|electrical|firmware|embedded|asic|fpga|pcba?|civil|chemical|robotics|mechatronics?|aerospace|avionics|structural|manufacturing|industrial (engineer|engineering|design|automation|controls)|process engineer(ing)?|materials?|biomedical|nuclear|optical|photonics|rf|analog|circuits?|silicon|semiconductors?|design verification|physical design|vlsi|thermal|power electronics|battery|propulsion|cad|hvac|facilities|construction|environmental|petroleum|mining|geotechnical|field engineer|controls engineer|gnc|packaging)\b",
    )
});

/// Transportation, water, power-grid, plant, instrumentation and controls engineering: the roles
/// engineering firms (HNTB, Sargent & Lundy, AECOM, Jacobs) post as "Engineering Intern"
/// variants. Dropped like [`HARDWARE_EXCLUDE`], except that a title which also says
/// "software" or names a security role stays ("Software/Controls Engineering Intern",
/// "Cybersecurity Intern - Systems and Organizations Controls").
static CIVIL_POWER_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"\b(roadway|highway|bridge|rail|railway|railroad|track design|traffic|transit|tunnel|drainage",
        r"|hydraulics|water|wastewater|piping|fire protection|design build|architectural|surveying",
        r"|land development|substation|transmission|power (generation|systems|delivery)",
        r"|instrumentation|controls|control systems|plant optimization|commissioning",
        r"|project engineer(ing)?|industrial (and )?systems)\b",
    ))
});

static SOFTWARE_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"\bsoftware\b"));

static NON_ENG_EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(product manag(er|ement)|associate product|apm|product intern|product owner|program manag(er|ement)|technical program|tpm|project manag(er|ement)|ux|user experience|(product|ux|ui|graphic|visual|interaction|industrial|game|motion|brand|web) design|design intern|marketing|sales|finance|financial|accounting|pr|public relations|communications?|legal|hr|human resources|people (ops|operations|team)|recruit(ing|ment)|talent|operations|ops|business|strategy|consulting|customer success|account (manager|executive)|content|technical writing|editorial|journalism|journalist|social media|community|partnerships?|investment|banking|actuarial|economics|policy|compliance|audit|tax|supply chain|procurement|logistics|administrative|clinical|nursing|pharmacy|customer service|underwriting|competitive intelligence|market (research|intelligence))\b",
    )
});

// ---------------------------------------------------------------------------
// Target non-SWE role tracks & tier matchers
// ---------------------------------------------------------------------------

/// Forward Deployed in an engineering context ("FDE" is expanded to "forward deployed engineer"
/// before matching). "Forward Deployed Strategist" is not an FDE role.
static FDE_ROLE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\bforward deployed\b.*\b(engineer|engineering|engineers|developer|software|swe|technologist)\b|\b(engineer|engineering|software|developer)\b.*\bforward deployed\b",
    )
});

/// Implementation / integration / deployment roles of any kind. Used only to keep such titles
/// past the role-noun and domain exclusions; the track comes from [`IMPL_ENGINEER`],
/// [`DATA_INTEGRATION`] and [`IMPL_GENERIC`].
static IMPL_TRACK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(implementation engineer(ing)?|deployment engineer(ing)?|integrations? engineer(ing)?|(software|ai|tech(nology)?|technical|cloud|saas|data|platform|erp|system|api) (implementation|integration))\b",
    )
});

/// Implementation / Integration / Deployment *Engineer* titles: engineering work, kept on the SWE
/// track (not FDE).
static IMPL_ENGINEER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(implementation|deployment|integrations?) (engineer|engineering|developer)\b")
});

/// "Data Integration Intern": ETL work on the Data Engineering track.
static DATA_INTEGRATION: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bdata (integration|implementation)s?\b"));

/// Generic implementation / integration titles ("Technology Integration Solutions Intern",
/// "System Implementation Intern"): enterprise systems work, not FDE.
static IMPL_GENERIC: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(software|ai|tech|technology|technical|cloud|saas|platform|erp|system|systems|api|it|enterprise|solutions?) (implementation|integration)s?\b",
    )
});

/// Sales Engineer / Solutions Engineer / Solutions Architect / Pre-Sales / Customer Engineer.
static SOLUTIONS_TRACK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b((sales|pre ?sales|technical sales|solutions?|customer) (engineer(ing)?|architect(ure)?|developer)|(ai|cloud|data|software|tech(nology)?|technical|security|cyber|automation|enterprise|platform) solutions? (intern|internship|co op|coop|specialist|consultant)|technical sales (intern|internship|co op|coop)|pre ?sales (intern|internship|co op|coop|consultant|specialist)|sales engineer(ing)?)\b",
    )
});

/// Enterprise Systems / Integration: SAP, Salesforce, Workday, Oracle ERP/Cloud, ServiceNow, ERP.
static ENTERPRISE_TRACK: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"\b(sap|abap|salesforce|workday|servicenow|netsuite|peoplesoft|dynamics 365|erp",
        r"|oracle (erp|cloud|fusion|ebs|hcm|scm|cx|netsuite|database|db|apps?|applications?|integration|technical|consultant|developer|engineer|analyst|intern)",
        r"|enterprise (systems?|applications?|apps?|integration|erp))\b",
        r"|\b(developer|engineer(ing)?|architect|consultant|analyst|integration|implementation|admin(istrator)?|intern)\b.*\boracle\b",
    ))
});

/// Cybersecurity: Security Engineer, AppSec, InfoSec, SOC Analyst, Security Operations, GRC.
/// Carefully avoids Hardware SoC (System on Chip) by requiring analyst/security/cyber context for SOC.
static CYBERSECURITY_TRACK: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"\b(cyber ?security|cyber|infosec|information security|appsec|application security|secops|devsecops",
        r"|cloud security|network security|product security|platform security|offensive security|defensive security|software security",
        r"|security (engineer(ing)?|software|developer|analyst|architect|operations|specialist|consultant|intern|internship|co op|coop|compliance|governance|risk|assurance|audit|platforms?|workflow|identity|automation)",
        r"|soc analyst|security operations( center)?",
        r"|penetration test(er|ing)?|pentest(er|ing)?|red team|blue team|purple team",
        r"|threat (intel(ligence)?|detection|hunting|analyst|engineer)",
        r"|vulnerability (management|analyst|engineer)",
        r"|iam (engineer|analyst|intern|specialist)|identity (and )?access management",
        r"|grc (analyst|engineer|intern|internship|co op|coop|specialist|consultant)",
        r"|governance risk (and )?compliance|information assurance)\b",
        r"|\b(cyber ?security|cyber|security|threat|incident|infosec|secops)\b.*\bsoc\b",
        r"|\bsoc\b.*\b(cyber ?security|cyber|security|threat|incident|infosec|secops)\b",
    ))
});

/// Fallback security tag for SWE roles already passing the filter (e.g. "SWE Intern, Security").
static SECURITY_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"\bsecurity\b"));

/// Cloud / DevOps / SRE / Infrastructure / Platform / SysAdmin / Network Infra.
/// "cloud" and "infrastructure" only count when followed by a technical noun, so
/// "Cloud Kitchen" and "Green Infrastructure Maintenance" stay out.
static CLOUD_DEVOPS_TRACK: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"\b(devops|site reliability",
        r"|cloud (engineer(ing)?|infrastructure|infra|platform|operations|ops|architect(ure)?|systems?|native|computing|developer|software|intern|internship|co op|coop",
        r"|services?|media|storage|network(ing)?|automation|deployment|migration|technolog(y|ies)|applications?|apps?|admin(istrator|istration)?)",
        r"|infrastructure (engineer(ing)?|software|developer|platform|operations|ops|systems?|intern|internship|co op|coop",
        r"|deployment|automation|protection|security|architect(ure)?|development|reliability|monitoring|network(ing)?|tool(s|ing)|as code)",
        r"|critical infrastructure",
        r"|infra (engineer(ing)?|software|developer|intern|internship|co op|coop)",
        r"|platform (engineer(ing)?|infrastructure|infra)",
        r"|kubernetes|k8s|terraform|ci cd|cicd",
        r"|release engineer(ing)?|build engineer(ing)?|production engineer(ing)?|reliability engineer(ing)?",
        r"|distributed systems?",
        r"|systems? (administrator|admin|reliability|infrastructure)|sys ?admin",
        r"|linux (engineer(ing)?|admin(istrator)?|systems?)",
        r"|network (engineer(ing)?|infrastructure|automation|cloud|operations|ops))\b",
    ))
});

/// Data Center Operations / Infrastructure / Technician (distinct from silicon/chip hardware).
static DATACENTER_OPS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\bdata ?center (operations?|ops|infrastructure|infra|engineer(ing)?|technician|intern|internship|co op|coop|systems?|network(ing)?|deployment)\b",
    )
});

/// Fallback cloud/infra tag for SWE roles already passing the filter (e.g. "SWE Intern - Cloud").
static CLOUD_INFRA_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"\b(cloud|infra|infrastructure)\b"));

static FULL_STACK_TIER: LazyLock<Regex> = LazyLock::new(|| re(r"\bfull stack\b"));
static DATA_ENG_TIER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(data (engineer(ing)?|platform|infrastructure|pipelines?|warehouse|warehousing)|analytics engineer(ing)?|business intelligence engineer(ing)?|bi engineer(ing)?|etl|big data)\b",
    )
});
static AI_ENG: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(ai (software |product )?(engineer|engineering|developer)|applied ai|gen ?ai|generative ai|llms?)\b",
    )
});
/// The engineering-role subset of `AI_ENG`, strong enough to override hardware domain words
/// ("Applied AI Engineer Intern - Silicon Engineering", "Manufacturing AI Engineering Intern").
/// A bare AI topic ("Hardware Design Intern - GenAI") does not override.
static AI_ENG_ROLE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(ai (software |product )?(engineer|engineering|developer|development)|applied ai|(gen ?ai|generative ai|llms?) (engineer|engineering|developer|development))\b",
    )
});
static OTHER_TIER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(frontend|backend|ui (engineer|developer)|ux engineer(ing)?|web (design )?(developer|engineer|development)|design engineer(ing)?|ai|artificial intelligence|gen ?ai|generative|llms?|machine learning|mobile|ios|android|react native|flutter|distributed|systems?|site reliability|devops|devsecops|appsec|infosec|cyber ?security|product engineer(ing)?|solutions? engineer(ing)?|sales engineer(ing)?|customer engineer(ing)?|implementation engineer(ing)?|integrations? engineer(ing)?|embedded|firmware)\b",
    )
});
static SWE_TIER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(software|developer|programmer|programming|coding|engineer|engineering|technical|technology|tech|computer science|computer engineering|cs|rnd|(application|software|web) development)\b",
    )
});

/// Bare "SoC" (System on Chip) in hardware listings, distinct from Security Operations Center.
static HARDWARE_SOC_RE: LazyLock<Regex> = LazyLock::new(|| re(r"\bsoc\b"));

/// Software intern/co-op phrasing that overrides hardware domain words ("Robotics Software Co-op").
static SOFTWARE_INTERN_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bsoftware (intern|internship|co op|coop)\b"));
/// "Research and Development" / "R&D" is engineering, not research science.
static RND_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(research and development|research development|r d)\b"));

/// Lowercase, alias-expanded, punctuation-free title used by the role classifier.
fn role_text(title: &str) -> String {
    let lowered = title.to_lowercase().replace(['’', '‘', '`', '\''], "");
    let expanded = expand_title_aliases(&lowered);
    let spaced = expanded
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    RND_RE.replace_all(&spaced, "rnd").into_owned()
}

fn category_tokens(category: Option<&str>) -> Vec<String> {
    category
        .unwrap_or_default()
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Infer the best-matching `RoleTrack` for an already-accepted posting title (used to backfill
/// legacy `postings.csv` rows that predate the `role_track` column).
pub fn infer_role_track(title: &str) -> RoleTrack {
    let s = role_text(title);
    if s.is_empty() {
        return RoleTrack::Swe;
    }
    assign_role_track(&s)
}

fn assign_role_track(s: &str) -> RoleTrack {
    if FDE_ROLE.is_match(s) {
        return RoleTrack::Fde;
    }
    if EXPLICIT_SWE_TRACK.is_match(s) {
        // "Security Software Engineer" and "Software Engineer - Platform Security" are security
        // roles; every other Software Engineer / Developer title is SWE, whatever the team.
        return if CYBERSECURITY_TRACK.is_match(s) {
            RoleTrack::Cybersecurity
        } else {
            RoleTrack::Swe
        };
    }
    domain_role_track(s)
}

/// The track a title's domain words point to, ignoring an explicit Software Engineer title.
fn domain_role_track(s: &str) -> RoleTrack {
    if SOLUTIONS_TRACK.is_match(s) {
        return RoleTrack::Solutions;
    }
    if ENTERPRISE_TRACK.is_match(s) {
        return RoleTrack::Enterprise;
    }
    if DATA_INTEGRATION.is_match(s) {
        return RoleTrack::DataEng;
    }
    if IMPL_ENGINEER.is_match(s) {
        return RoleTrack::Swe;
    }
    if IMPL_GENERIC.is_match(s) {
        return RoleTrack::Enterprise;
    }
    if CYBERSECURITY_TRACK.is_match(s) {
        return RoleTrack::Cybersecurity;
    }
    if DATACENTER_OPS.is_match(s) {
        return RoleTrack::CloudDevops;
    }
    if DATA_ENG_TIER.is_match(s) {
        return RoleTrack::DataEng;
    }
    if CLOUD_DEVOPS_TRACK.is_match(s) {
        return RoleTrack::CloudDevops;
    }
    if SECURITY_WORD.is_match(s) {
        return RoleTrack::Cybersecurity;
    }
    if CLOUD_INFRA_WORD.is_match(s) {
        return RoleTrack::CloudDevops;
    }
    RoleTrack::Swe
}

/// Role tier + role track for included postings, or `None` when the role should be dropped.
///
/// Tiers (used for priority sorting):
/// - `1`: SWE / general engineering
/// - `2`: Full Stack
/// - `3`: Forward Deployed / Implementation / Sales & Solutions Engineering
/// - `4`: Specialty tracks (Frontend, Backend, AI Eng, Mobile, Cloud/DevOps/Infra/Data Center,
///   Cybersecurity/SOC/GRC, Enterprise Systems, Product Eng)
/// - `5`: Data Engineering / Analytics Engineering
pub fn classify_role(title: &str, category: Option<&str>) -> Option<(u8, RoleTrack)> {
    let s = role_text(title);
    if s.is_empty() {
        return None;
    }

    // 1. Exclusions FIRST.
    if QA_EXCLUDE.is_match(&s) || IT_HARD_EXCLUDE.is_match(&s) {
        return None;
    }

    let core = EXPLICIT_CORE.is_match(&s) || FDE_ROLE.is_match(&s);
    let software_consultant = SOFTWARE_CONSULTANT.is_match(&s);
    let tech_analyst = TECH_ANALYST.is_match(&s);
    let hard_non_tech_fn = HARD_NON_TECH_FUNCTION.is_match(&s);
    let hard_non_tech_noun = HARD_NON_TECH_NOUN.is_match(&s);

    let solutions_role = SOLUTIONS_TRACK.is_match(&s) && !hard_non_tech_fn && !hard_non_tech_noun;
    let enterprise_role = ENTERPRISE_TRACK.is_match(&s) && !hard_non_tech_fn && !hard_non_tech_noun;
    let impl_role = IMPL_TRACK.is_match(&s) && !hard_non_tech_fn && !hard_non_tech_noun;
    let cyber_role = CYBERSECURITY_TRACK.is_match(&s) && !hard_non_tech_fn && !hard_non_tech_noun;
    let cloud_devops_role =
        CLOUD_DEVOPS_TRACK.is_match(&s) && !hard_non_tech_fn && !hard_non_tech_noun;
    let datacenter_ops = DATACENTER_OPS.is_match(&s) && !hard_non_tech_fn && !hard_non_tech_noun;

    // Pure research / scientist roles stay excluded unless the title is core SWE.
    if RESEARCH_ROLE_EXCLUDE.is_match(&s) && !core {
        return None;
    }

    // Other non-engineering role nouns (analyst, consultant, technician, manager, designer, ...)
    // stay excluded unless overridden by core SWE, bank tech analyst, or an explicit target track
    // whose titles legitimately use analyst/consultant/technician (SOC Analyst, GRC Analyst,
    // SAP/Workday Consultant/Analyst, Solutions/Implementation Specialist, Data Center Technician).
    let role_noun_override = core
        || software_consultant
        || tech_analyst
        || solutions_role
        || enterprise_role
        || impl_role
        || cyber_role
        || datacenter_ops;
    if ROLE_NOUN_EXCLUDE.is_match(&s) && !role_noun_override {
        return None;
    }

    // Hardware exclusions (including bare Hardware SoC = System on Chip) are only overridden by
    // core SWE, explicit "Software Intern/Co-op", or AI engineering role titles. Civil, power
    // and controls work also stays when the title says "software" or names a security role.
    let hardware_soc = HARDWARE_SOC_RE.is_match(&s) && !cyber_role;
    let hardware_override = core || SOFTWARE_INTERN_RE.is_match(&s) || AI_ENG_ROLE.is_match(&s);
    if (HARDWARE_EXCLUDE.is_match(&s) || hardware_soc) && !hardware_override {
        return None;
    }
    let civil_power_override = hardware_override || cyber_role || SOFTWARE_WORD.is_match(&s);
    if CIVIL_POWER_EXCLUDE.is_match(&s) && !civil_power_override {
        return None;
    }

    let explicit_keep = core
        || software_consultant
        || EXPLICIT_KEEP.is_match(&s)
        || solutions_role
        || enterprise_role
        || impl_role
        || cyber_role
        || cloud_devops_role
        || datacenter_ops;
    let domain_excluded =
        ML_RESEARCH_EXCLUDE.is_match(&s) || IT_EXCLUDE.is_match(&s) || NON_ENG_EXCLUDE.is_match(&s);
    if domain_excluded && !explicit_keep {
        return None;
    }

    // 2. Source category gates (Simplify: Software, AI/ML/Data, Hardware, Product, Quant).
    let cat = category_tokens(category);
    let has_cat = |names: &[&str]| cat.iter().any(|t| names.contains(&t.as_str()));
    if has_cat(&["hardware"]) && !core && !datacenter_ops {
        return None;
    }
    if has_cat(&["product"]) && !core && !solutions_role && !enterprise_role && !impl_role {
        return None;
    }
    if has_cat(&["quant", "quantitative"]) && !core {
        return None;
    }
    if has_cat(&["ai", "ml", "data", "machine"])
        && !(AI_ENG.is_match(&s) || DATA_ENG_TIER.is_match(&s) || explicit_keep)
    {
        return None;
    }

    // 3. Verify the role matched an included engineering/target track, then assign tier + track.
    let included = FDE_ROLE.is_match(&s)
        || software_consultant
        || solutions_role
        || enterprise_role
        || impl_role
        || cyber_role
        || cloud_devops_role
        || datacenter_ops
        || FULL_STACK_TIER.is_match(&s)
        || DATA_ENG_TIER.is_match(&s)
        || OTHER_TIER.is_match(&s)
        || SWE_TIER.is_match(&s)
        || has_cat(&["software"]);
    if !included {
        return None;
    }

    let track = assign_role_track(&s);

    match track {
        RoleTrack::Fde | RoleTrack::Solutions => Some((3, track)),
        RoleTrack::Enterprise | RoleTrack::Cybersecurity | RoleTrack::CloudDevops => {
            Some((4, track))
        }
        RoleTrack::DataEng => Some((5, track)),
        RoleTrack::Swe => {
            if FULL_STACK_TIER.is_match(&s) {
                Some((2, track))
            } else if OTHER_TIER.is_match(&s) || domain_role_track(&s) != RoleTrack::Swe {
                // Specialty SWE: "Software Engineer Intern - Cloud", "... - Data Platform".
                Some((4, track))
            } else {
                Some((1, track))
            }
        }
    }
}

/// Role tier for included tracks, or `None` when the role should be dropped.
pub fn classify_role_tier(title: &str, category: Option<&str>) -> Option<u8> {
    classify_role(title, category).map(|(tier, _)| tier)
}

// ---------------------------------------------------------------------------
// Decision-1 tie-breaker for broad titles
// ---------------------------------------------------------------------------

/// Words that say nothing about the role ("Summer 2027 Technology Intern" is "technology").
/// Numbers (years, requisition ids) are dropped as well.
#[rustfmt::skip]
const TITLE_FILLER: &[&str] = &[
    "intern", "interns", "internship", "internships", "co", "op", "coop", "student", "students",
    "summer", "fall", "autumn", "spring", "winter", "program", "programme", "undergraduate",
    "undergrad", "position", "opportunity", "role", "the", "and", "of", "for", "in", "a", "an",
    "early", "career", "careers", "req", "requisition",
];

/// The words of a [`role_text`] title that name the role, in order: "Engineering Intern -
/// Summer 2027" and "Summer Engineering Internship" are both "engineering".
fn title_residual(s: &str) -> String {
    s.split_whitespace()
        .filter(|w| !TITLE_FILLER.contains(w) && !w.chars().all(|c| c.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Titles that name no specific discipline once filler is removed.
static BROAD_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(technology|tech|technical|engineering|engineer|software consultant|software consulting|technology rotational|engineering rotational)$",
    )
});

/// True for titles too broad for the rules to place reliably ("Technology Intern", "Tech
/// Intern", "Engineering Intern", "Software Consultant Intern", "Technology Integration
/// Solutions Intern", "Implementation Engineer Intern"). [`refine_ambiguous_role_tracks`] asks
/// Decision-1 about these.
pub fn is_ambiguous_role_title(title: &str) -> bool {
    let s = role_text(title);
    if s.is_empty() || FDE_ROLE.is_match(&s) {
        return false;
    }
    BROAD_TITLE.is_match(&title_residual(&s))
        || IMPL_ENGINEER.is_match(&s)
        || IMPL_GENERIC.is_match(&s)
}

/// Track and tier the current title rules give a row already saved in `postings.csv`, or
/// `None` when they reject it. Saved rows keep neither their source nor its category, so the
/// level check assumes an internship-only source and the role check Simplify's permissive
/// Software category: only a title the rules reject on its own words is turned away.
pub fn reclassify_saved_title(title: &str) -> Option<(u8, RoleTrack)> {
    if !passes_level_and_degree(title, &[], true) {
        return None;
    }
    classify_role(title, Some("Software"))
}

/// `<data_dir>/role_decisions.json`: one Decision-1 answer per company and broad title, kept
/// forever.
pub const ROLE_DECISIONS_FILE: &str = "role_decisions.json";

/// Separates the company from the title in a [`role_decision_key`].
const ROLE_DECISION_KEY_SEPARATOR: char = '|';

/// Answers below this confidence are cached but leave the rule-based track in place.
pub const ROLE_DECISION_MIN_CONFIDENCE: f64 = 0.5;

/// Decision-1's answer for a title that is not a target engineering internship at all.
pub const NON_TARGET_TRACK: &str = "non_target";

/// One cached Decision-1 answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleDecision {
    /// A [`RoleTrack`] key, or [`NON_TARGET_TRACK`].
    pub track: String,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub updated_at: String,
}

/// Decision-1 answers keyed by company and normalized title ([`role_decision_key`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RoleDecisionCache {
    pub titles: BTreeMap<String, RoleDecision>,
}

impl RoleDecisionCache {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(ROLE_DECISIONS_FILE)
    }

    /// Answers keyed by title alone, from before keys named the company, are left out: no key
    /// matches them any more, and the next save drops them.
    pub fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let mut cache: Self = read_json_or_default(&Self::path(data_dir))?;
        cache
            .titles
            .retain(|key, _| key.contains(ROLE_DECISION_KEY_SEPARATOR));
        Ok(cache)
    }

    pub fn save(&self, data_dir: &Path) -> anyhow::Result<()> {
        write_json_atomic(&Self::path(data_dir), self)
    }
}

/// Cache key for a broad title at one company: the company's [`company_key`], `|`, then the
/// title's role words ([`title_residual`]: lowercase, aliases expanded, punctuation, years,
/// seasons and intern / co-op boilerplate removed). "Engineering Intern" means civil work at
/// HNTB and software at Stripe, but the same thing in every season's wording at either.
///
/// [`company_key`]: crate::pipeline::company_tags::company_key
pub fn role_decision_key(company: &str, title: &str) -> String {
    let s = role_text(title);
    let residual = title_residual(&s);
    let title = if residual.is_empty() { s } else { residual };
    format!(
        "{}{ROLE_DECISION_KEY_SEPARATOR}{title}",
        crate::pipeline::company_tags::company_key(company)
    )
}

fn role_track_question() -> BTreeMap<String, DecisionQuestion> {
    BTreeMap::from([(
        "role_track".to_string(),
        DecisionQuestion::choice(
            "Which track best describes this internship for a computer science undergraduate? \
             Judge the work the intern would do, using the title, the company posting it and \
             what that company does.",
            [
                ("swe", "Software engineering: building software, applications, web, mobile, backend, or general programming, including engineering titles that do not name a discipline at software or tech companies."),
                ("fde", "Forward deployed engineering: software engineers embedded with customers to deploy and adapt the product."),
                ("cloud_devops", "Cloud, DevOps, SRE, infrastructure, platform, networking or systems administration work."),
                ("cybersecurity", "Security engineering, application security, security operations, or governance, risk and compliance."),
                ("data_eng", "Data engineering: pipelines, ETL, data integration, warehouses, analytics engineering."),
                ("solutions", "Solutions, sales or implementation engineering: customer-facing technical pre-sales or rollout work."),
                ("enterprise", "Enterprise systems: configuring or integrating ERP, CRM or HR platforms such as SAP, Salesforce, Workday, Oracle or ServiceNow."),
                (NON_TARGET_TRACK, "Not a software internship: IT help desk or support, hardware, mechanical, civil, transportation, power, utility or other non-software engineering (including untitled engineering internships at engineering, construction or utility firms), business, analyst, operations or consulting work."),
            ],
        ),
    )])
}

/// Ask Decision-1 which track each broad title ([`is_ambiguous_role_title`]) belongs to, at most
/// once per company and title ([`role_decision_key`]; answers are kept in
/// `<data_dir>/role_decisions.json`), then move those postings to that track. The question
/// names the company and, when the postings carry them, its type and industry. Postings
/// Decision-1 calls non-target, or whose track is not in `enabled_tracks`, are removed;
/// `applied` and `skipped` postings are always kept.
///
/// Without a client, on a rate limit, or when the client is unavailable, the rule-based tracks
/// stay as they are and at most one warning is returned. Answers below
/// [`ROLE_DECISION_MIN_CONFIDENCE`] are cached but not applied.
pub async fn refine_ambiguous_role_tracks(
    postings: &mut Vec<Posting>,
    decision_client: Option<&DecisionClient>,
    model_override: Option<&str>,
    data_dir: &Path,
    enabled_tracks: &[String],
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut by_title: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, p) in postings.iter().enumerate() {
        if is_ambiguous_role_title(&p.title) {
            by_title
                .entry(role_decision_key(&p.company, &p.title))
                .or_default()
                .push(i);
        }
    }
    if by_title.is_empty() {
        return warnings;
    }

    let mut cache = RoleDecisionCache::load(data_dir).unwrap_or_else(|e| {
        warnings.push(format!("role tracks: {e:#}; starting a new cache"));
        RoleDecisionCache::default()
    });

    let pending: Vec<String> = by_title
        .keys()
        .filter(|k| !cache.titles.contains_key(*k))
        .cloned()
        .collect();
    if let (Some(client), false) = (decision_client, pending.is_empty()) {
        let model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(client.model())
            .to_string();
        let postings_ref: &[Posting] = postings;
        let by_title_ref = &by_title;
        // An unavailable client fails its first call without sending anything, which stops
        // the pass.
        let batch = run_decision_batch(pending, |key| {
            let state = role_decision_state(postings_ref, &by_title_ref[&key]);
            let model = model.as_str();
            async move {
                match client
                    .decide(Some(model), &state, role_track_question())
                    .await
                {
                    Ok(resp) => match resp.choice("role_track") {
                        Some(answer) => {
                            let decision = RoleDecision {
                                track: answer.choice.clone(),
                                confidence: crate::pipeline::choice_confidence(answer),
                                model: model.to_string(),
                                updated_at: chrono::Utc::now().to_rfc3339(),
                            };
                            (key, Some(decision), None)
                        }
                        None => (
                            key,
                            None,
                            Some(DecisionError::InvalidResponse(
                                "no role_track answer".into(),
                            )),
                        ),
                    },
                    Err(e) => (key, None, Some(e)),
                }
            }
        })
        .await;
        if let Some(w) = batch.warning(
            "role tracks",
            "broad title",
            "they keep their rule-based track",
        ) {
            warnings.push(w);
        }
        if !batch.done.is_empty() {
            for (key, decision) in batch.done {
                cache.titles.insert(key, decision);
            }
            if let Err(e) = cache.save(data_dir) {
                warnings.push(format!(
                    "role tracks: could not save the decision cache: {e:#}"
                ));
            }
        }
    }

    let enabled = enabled_role_tracks(enabled_tracks);
    let mut remove = vec![false; postings.len()];
    for (key, indexes) in &by_title {
        let Some(decision) = cache.titles.get(key) else {
            continue;
        };
        if decision.confidence < ROLE_DECISION_MIN_CONFIDENCE {
            continue;
        }
        let track = RoleTrack::from_key(&decision.track);
        for &i in indexes {
            let p = &mut postings[i];
            if crate::storage::merge::is_sticky_posting_status(&p.status) {
                if let Some(track) = track {
                    set_track(p, track);
                }
                continue;
            }
            match track {
                Some(track) if enabled.contains(&track) => set_track(p, track),
                _ => remove[i] = true,
            }
        }
    }
    let mut i = 0;
    postings.retain(|_| {
        let keep = !remove[i];
        i += 1;
        keep
    });
    warnings
}

fn set_track(p: &mut Posting, track: RoleTrack) {
    if p.role_track != track.as_str() {
        p.role_track = track.as_str().to_string();
        p.role_tier = track.default_tier();
    }
}

/// Context for one company's broad title: the title (and up to two other wordings of it), the
/// company, its type and industry when known, and up to three locations.
fn role_decision_state(postings: &[Posting], indexes: &[usize]) -> String {
    use crate::pipeline::company_tags::{company_type_description, industry_description};
    let first = &postings[indexes[0]];
    let mut titles: Vec<&str> = Vec::new();
    let mut locations: Vec<&str> = Vec::new();
    let mut company_type = None;
    let mut industry = None;
    for &i in indexes {
        let p = &postings[i];
        let title = p.title.trim();
        if titles.len() < 3 && !titles.contains(&title) {
            titles.push(title);
        }
        if locations.len() < 3
            && !p.locations.trim().is_empty()
            && !locations.contains(&p.locations.as_str())
        {
            locations.push(&p.locations);
        }
        company_type = company_type.or_else(|| company_type_description(&p.company_type));
        industry = industry.or_else(|| industry_description(&p.industry));
    }
    let mut state = format!("Internship title: {}\n", titles[0]);
    if titles.len() > 1 {
        state.push_str(&format!("Also posted as: {}\n", titles[1..].join("; ")));
    }
    state.push_str(&format!("Company: {}\n", first.company.trim()));
    if let Some(company_type) = company_type {
        state.push_str(&format!("Company type: {company_type}\n"));
    }
    if let Some(industry) = industry {
        state.push_str(&format!("Company industry: {industry}\n"));
    }
    if !locations.is_empty() {
        state.push_str(&format!("Locations: {}\n", locations.join(" | ")));
    }
    state
}

// ---------------------------------------------------------------------------
// Level / degree
// ---------------------------------------------------------------------------

static INTERN_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(interns?|internships?|winternship|co-?ops?|co op|students?|undergrad(uate)?s?)\b")
});
/// Apprenticeships, returning new-grad roles, and roles open only to the company's own current
/// or former interns ("(For Current/Former HNTB Interns Only)").
static NON_INTERNSHIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(apprentices?|apprenticeships?|returning new grad|previous .*interns? only|(current|former|prior|returning)[^()]{0,30}interns?\s+only)\b",
    )
});
static SENIOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(new grads?|new graduates?|senior|sr|staff|principal|manager|director|lead|ii|iii|iv|full[- ]time|head of|vp|experienced|mid[- ]level)\b",
    )
});
static PHD_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(\bph\.?\s?d\b|\bdoctora(te|l)\b|\bpost-?docs?\b|\bpost-?doctoral\b|\bmasters? only\b|\bmaster's only\b|\bms/phd\b|\bm\.s\./ph\.d|\bgraduate students?\b|\bgrad students?\b)",
    )
});
static MASTERS_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(\bmaster's\b|\bmasters\b|\bmba\b|\bm\.s\.|\bms (student|candidate|degree|program)\b|\bms/|\bmsc\b|\bm\.eng\b|\bmeng\b)",
    )
});
static UNDERGRAD_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(\bundergrad(uate)?s?\b|\bbachelor'?s?\b|\bbs/|\bbs\b|\bb\.s\.|\bba/|\bb\.a\.|\bbsc\b|\bbeng\b|\bassociate'?s? degree\b)",
    )
});

fn degree_is_undergrad_friendly(d: &str) -> bool {
    let d = d.trim().to_lowercase();
    d.contains("bachelor")
        || d.contains("undergrad")
        || d.contains("associate")
        || d.contains("high school")
        || d.contains("any")
        || matches!(
            d.as_str(),
            "bs" | "ba" | "b.s." | "b.a." | "bsc" | "b.sc." | "beng"
        )
        || d.starts_with("bs ")
        || d.starts_with("ba ")
}

fn degree_is_graduate(d: &str) -> bool {
    let d = d.trim().to_lowercase();
    d.contains("phd")
        || d.contains("ph.d")
        || d.contains("doctor")
        || d.contains("master")
        || d.contains("mba")
        || matches!(d.as_str(), "ms" | "m.s." | "msc" | "m.sc." | "meng")
}

/// Intern/co-op level check plus PhD-only / Master's-only rejection (title + `degrees`).
pub fn passes_level_and_degree(
    title: &str,
    degrees: &[String],
    source_is_internship: bool,
) -> bool {
    let t = title.to_lowercase().replace(['’', '‘', '`'], "'");

    if NON_INTERNSHIP_RE.is_match(&t) {
        return false;
    }
    let level_ok = if INTERN_RE.is_match(&t) {
        true
    } else {
        // "Member of Technical Staff" is a job family, not a staff-level title.
        source_is_internship && !SENIOR_RE.is_match(&t.replace("member of technical staff", " "))
    };
    if !level_ok {
        return false;
    }

    let undergrad_mentioned = UNDERGRAD_RE.is_match(&t);
    if (PHD_RE.is_match(&t) || MASTERS_RE.is_match(&t)) && !undergrad_mentioned {
        return false;
    }

    if !degrees.is_empty() {
        let any_undergrad = degrees.iter().any(|d| degree_is_undergrad_friendly(d));
        let any_grad = degrees.iter().any(|d| degree_is_graduate(d));
        if any_grad && !any_undergrad {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Seasons
// ---------------------------------------------------------------------------

/// Target recruiting window: Summer 2027 + Fall 2027 (incl. co-ops in that window).
const TARGET_YEAR: i32 = 2027;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Term {
    Spring,
    Summer,
    Fall,
    Winter,
}

impl Term {
    fn label(self) -> &'static str {
        match self {
            Term::Spring => "Spring",
            Term::Summer => "Summer",
            Term::Fall => "Fall",
            Term::Winter => "Winter",
        }
    }

    fn parse(tok: &str) -> Option<Term> {
        Some(match tok {
            "summer" => Term::Summer,
            "fall" | "autumn" => Term::Fall,
            "spring" => Term::Spring,
            "winter" => Term::Winter,
            // Month ranges, e.g. "Co-op (May - August 2027)" / "January - April 2027".
            "january" | "jan" | "february" | "feb" | "march" | "april" | "apr" => Term::Spring,
            "may" | "june" | "jun" | "july" | "jul" | "august" | "aug" => Term::Summer,
            "september" | "sept" | "sep" | "october" | "oct" | "november" | "nov" | "december"
            | "dec" => Term::Fall,
            _ => return None,
        })
    }
}

#[derive(Debug, Default)]
struct SeasonScan {
    pairs: Vec<(Term, i32)>,
    bare_years: Vec<i32>,
    named_terms: Vec<Term>,
    coop: bool,
}

static SEASON_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| re(r"[a-z]+|[0-9]+"));
static COOP_WORD_RE: LazyLock<Regex> = LazyLock::new(|| re(r"\bco[- ]?ops?\b"));

fn is_grad_context(tok: &str) -> bool {
    tok.starts_with("grad") || tok == "class"
}

/// Extract `(term, year)` pairs, bare years, and co-op mentions from free text.
/// Years in graduation context ("Class of 2028", "2028 grads") are ignored.
fn scan_seasons(text: &str, out: &mut SeasonScan) {
    let lowered = text.to_lowercase();
    if COOP_WORD_RE.is_match(&lowered) {
        out.coop = true;
    }
    let tokens: Vec<&str> = SEASON_TOKEN_RE
        .find_iter(&lowered)
        .map(|m| m.as_str())
        .collect();
    // Season words only bind to a year that follows within `MAX_GAP` words, so
    // "Summer Intern 2027" binds while "Spring Boot Developer Intern 2027" does not.
    const MAX_GAP: usize = 2;
    const CONNECTORS: &[&str] = &["and", "or", "to", "through", "thru", "until", "of"];
    let mut pending: Vec<Term> = Vec::new();
    let mut gap = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if let Some(term) = Term::parse(tok) {
            // A year may precede the term, or be implicit in a 2027 tracker.
            if matches!(*tok, "spring" | "summer" | "winter" | "fall" | "autumn") {
                if (*tok == "spring" && tokens.get(i + 1) == Some(&"boot"))
                    || tokens[i.saturating_sub(2)..i]
                        .iter()
                        .any(|t| is_grad_context(t))
                {
                    continue;
                }
                out.named_terms.push(term);
            }
            pending.push(term);
            gap = 0;
            continue;
        }
        if !tok.chars().all(|c| c.is_ascii_digit()) {
            if !CONNECTORS.contains(tok) {
                gap += 1;
                if gap > MAX_GAP {
                    pending.clear();
                }
            }
            continue;
        }
        let year = match tok.len() {
            4 => tok.parse::<i32>().ok().filter(|y| (2000..2100).contains(y)),
            2 if !pending.is_empty() => tok
                .parse::<i32>()
                .ok()
                .filter(|y| (20..40).contains(y))
                .map(|y| 2000 + y),
            _ => None,
        };
        let Some(year) = year else { continue };
        let lookback = &tokens[i.saturating_sub(3)..i];
        let grad_context = lookback.iter().any(|t| is_grad_context(t))
            || tokens.get(i + 1).is_some_and(|t| is_grad_context(t));
        if grad_context {
            pending.clear();
            continue;
        }
        if pending.is_empty() {
            out.bare_years.push(year);
        } else {
            out.pairs.extend(pending.drain(..).map(|t| (t, year)));
        }
    }
}

/// Season filter. Keeps Summer/Fall(Autumn) 2027 and co-ops in that window; drops postings
/// whose stated seasons are all outside it (Spring/Winter 2027, 2026, 2028, ...).
///
/// With no stated season (`N/A`, `Rolling`, empty, ...) the posting is kept as
/// `["unspecified"]` when `max(posted, updated) >= cutoff`, or when the source exposes no date
/// at all, unless the title carries an out-of-window year.
pub fn filter_seasons(
    seasons: &[String],
    title: &str,
    posted: Option<NaiveDate>,
    updated: Option<NaiveDate>,
    cutoff: NaiveDate,
) -> Option<Vec<String>> {
    // A role's explicit start term takes precedence over tracker-wide defaults.
    let mut scan = SeasonScan::default();
    scan_seasons(title, &mut scan);
    if scan.pairs.is_empty() {
        if !scan.bare_years.is_empty() && !scan.bare_years.contains(&TARGET_YEAR) {
            return None;
        }
        if scan.named_terms.is_empty() {
            for s in seasons {
                scan_seasons(s, &mut scan);
            }
        }
        if scan.pairs.is_empty() {
            for term in scan.named_terms {
                scan.pairs.push((term, TARGET_YEAR));
            }
        }
    }

    let mut in_window: Vec<String> = Vec::new();
    for (term, year) in &scan.pairs {
        if *year == TARGET_YEAR && matches!(term, Term::Summer | Term::Fall) {
            let label = format!("{} {year}", term.label());
            if !in_window.contains(&label) {
                in_window.push(label);
            }
        }
    }
    if !in_window.is_empty() {
        return Some(in_window);
    }
    if !scan.pairs.is_empty() {
        return None;
    }

    if !scan.bare_years.is_empty() {
        if scan.bare_years.contains(&TARGET_YEAR) {
            let label = if scan.coop {
                format!("Co-op {TARGET_YEAR}")
            } else {
                TARGET_YEAR.to_string()
            };
            return Some(vec![label]);
        }
        return None;
    }

    match posted.max(updated) {
        None => Some(vec!["unspecified".to_string()]),
        Some(latest) if latest >= cutoff => Some(vec!["unspecified".to_string()]),
        Some(_) => None,
    }
}

pub fn passes_team_size(team_size: Option<u32>, min: u32, max: u32) -> bool {
    match team_size {
        Some(n) => n >= min && n <= max,
        None => true,
    }
}

// ---------------------------------------------------------------------------
// US-only location filter
// ---------------------------------------------------------------------------

const US_STATE_CODES: &[&str] = &[
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "FL", "GA", "HI", "ID", "IL", "IN", "IA",
    "KS", "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ",
    "NM", "NY", "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT",
    "VA", "WA", "WV", "WI", "WY", "DC", "PR",
];

/// Segment delimiters inside a single location string (`;`, `|`, `\n`, `•`, or ` / `).
static LOC_SPLIT_RE: LazyLock<Regex> = LazyLock::new(|| re(r"[;|\n•]|\s+/\s+"));

/// Negated US phrases that must not be treated as US locations.
static NEGATED_US_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[^a-z0-9])(?:non[- ]?us|outside(?: the)? (?:us|u\.s\.a?\.?|usa|united states))(?:$|[^a-z0-9])")
});

/// Explicit US country indicators (`United States`, `USA`, `U.S.`, `U.S.A.`, uppercase `US`,
/// or lowercase `us` in country-code position such as `Albion, IN, us` or `remote - us`).
static US_COUNTRY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i:\b(?:united states(?: of america)?|usa)\b)",
        r"|(?i:(?:^|[^a-z0-9])u\.s\.(?:a\.?)?(?:$|[^a-z0-9]))",
        r"|\bUS\b",
        r"|(?i:^us(?:$|[\s,/\-)])|(?:[,\-/(]\s*|\b(?:in|remote)\s+)us(?:$|[\s,/\-)]))"
    ))
});

/// Non-geographic work-model-only segments (`Remote`, `Hybrid`, `On-site`). Passing on their
/// own, but they do not rescue a posting whose only geographic locations are non-US (e.g.
/// `"Remote; Canada"`).
static BARE_WORK_MODEL_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:remote|work[- ]from[- ]home|wfh|hybrid|on[- ]?site|in[- ]?office|in[- ]?person|distributed|flexible)(?:\s*(?:or|/|&|-|,)\s*(?:remote|work[- ]from[- ]home|wfh|hybrid|on[- ]?site|in[- ]?office|in[- ]?person|distributed|flexible))*$")
});

/// US compound names that contain non-US country substrings (`New Mexico`, `New England`).
static US_COMPOUND_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(new mexico|new england)\b"));

static US_STATE_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(alabama|alaska|arizona|arkansas|california|colorado|connecticut|delaware|florida|georgia|hawaii|idaho|illinois|indiana|iowa|kansas|kentucky|louisiana|maine|maryland|massachusetts|michigan|minnesota|mississippi|missouri|montana|nebraska|nevada|new hampshire|new jersey|new mexico|new york|north carolina|north dakota|ohio|oklahoma|oregon|pennsylvania|rhode island|south carolina|south dakota|tennessee|texas|utah|vermont|virginia|washington|west virginia|wisconsin|wyoming|district of columbia|puerto rico)\b",
    )
});

static US_STATE_CODE_AFTER_COMMA_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r",\s*([A-Z]{2})\b"));
static US_STATE_CODE_END_UPPER_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:[-/\s])([A-Z]{2})(?:\s*\([^)]*\))?$"));
static US_STATE_CODE_COMMA_END_CI_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i),\s*([a-z]{2})(?:\s*\([^)]*\))?(?:\s*\)|$)"));

/// Non-US ISO-3166 alpha-2 country codes that do not collide with any US state code.
static NON_US_ISO_TRAILING_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i),\s*(uk|gb|fr|au|nz|jp|kr|sg|ie|nl|ch|es|it|pt|pl|se|no|dk|fi|be|at|cz|hu|ro|bg|gr|tr|ua|ru|cn|tw|hk|br|mx|cl|cr|ae|sa|za|ng|ke|eg|ph|vn|th|my|pk|ee|lv|lt|sk|hr|si|rs|am|lu|is|cy|ge|pe|eu)(?:\s*\([^)]*\))?(?:\s*\)|$)")
});
static NON_US_ISO_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(?:UK|GB|FR|AU|NZ|JP|KR|SG|IE|NL|CH|ES|IT|PT|PL|SE|DK|FI|CZ|HU|RO|BG|GR|TR|UA|RU|CN|TW|HK|BR|MX|CL|CR|AE|ZA|NG|KE|EG|PH|VN|TH|PK|EE|LV|LT|HR|SI|RS|LU|CY|EU|CAN)[-/]")
});

static CA_PROVINCE_UPPER_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?:,\s*|[-/]\s*|\bCAN[-/\s]+)(ON|BC|QC|AB|MB|SK|NS|NB|NL|PE|YT|NT|NU)\b")
});
static CA_PROVINCE_COMMA_END_CI_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i),\s*(on|bc|qc|ab|mb|sk|ns|nb|nl|pe|yt|nt|nu)(?:\s*\([^)]*\))?(?:\s*\)|$)")
});
static CAN_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^CAN(?:\b|[-/])"));

/// Non-US countries, regions, and provinces that do not double as common US city names.
static NON_US_STRICT_COUNTRY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)(?:^|[^a-z0-9])u\.k\.?(?:$|[^a-z0-9])",
        r"|(?i)\b(canada|quebec|québec|british columbia|alberta|manitoba|saskatchewan|nova scotia|newfoundland|yukon|nunavut|northwest territories|prince edward island|united kingdom|uk|great britain|britain|northern ireland|ireland|germany|deutschland|france|spain|españa|italy|italia|portugal|netherlands|belgium|belgië|belgique|switzerland|schweiz|suisse|finland|suomi|austria|österreich|czech(ia| republic)?|slovakia|slovenia|croatia|hungary|romania|bulgaria|estonia|latvia|lithuania|greece|cyprus|malta|turkey|türkiye|serbia|armenia|belarus|albania|bosnia|montenegro|macedonia|kosovo|luxembourg|iceland|israel|india|china|japan|south korea|korea|taiwan|hong kong|macau|singapore|australia|new south wales|queensland|western australia|south australia|tasmania|new zealand|brazil|brasil|colombia|argentina|chile|costa rica|uruguay|paraguay|ecuador|bolivia|venezuela|guatemala|dominican republic|jamaica|bermuda|cayman islands|british virgin islands|uae|united arab emirates|dubai|saudi arabia|qatar|bahrain|kuwait|oman|south africa|nigeria|kenya|egypt|morocco|tunisia|ghana|philippines|vietnam|thailand|indonesia|malaysia|pakistan|bangladesh|sri lanka|nepal|ukraine|russia|kazakhstan|azerbaijan|europe|european union|eu|eea|emea|apac|latam|dach|anz|nordics|benelux)\b"
    ))
});

/// Non-US countries/provinces that also exist as US cities (e.g. `New Brunswick, NJ`,
/// `Ontario, CA`, `Panama City, FL`, `Mexico, MO`) and should yield to an explicit US state.
static NON_US_AMBIGUOUS_PLACE_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(ontario|new brunswick|england|scotland|wales|poland|sweden|norway|denmark|panama|panamá|mexico|méxico|peru|perú)\b")
});

/// Foreign cities paired with a 2-letter ISO country code that collides with a US state code.
static DE_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(berlin|munich|münchen|frankfurt|hamburg|cologne|köln|stuttgart|düsseldorf|dusseldorf|leipzig|dresden|ehningen|karlsruhe|bonn|heidelberg|nuremberg|nürnberg|hannover|bremen|essen|dortmund|mannheim|aachen|freiburg|potsdam|regensburg|ingolstadt|walldorf)\b")
});
static IN_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(bengaluru|bangalore|hyderabad|mumbai|pune|gurugram|gurgaon|noida|new delhi|delhi|chennai|kolkata|ahmedabad|jaipur|kochi|chandigarh|trivandrum|thiruvananthapuram|indore|coimbatore|nagpur|vadodara|mysuru|mysore|navi mumbai|thane)\b")
});
static CA_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(toronto|vancouver|montreal|montréal|ottawa|waterloo|mississauga|markham|kanata|calgary|edmonton|halifax|winnipeg|quebec city|burnaby|kitchener|richmond hill|oakville|saskatoon|regina|saint-laurent|laval|gatineau|kelowna|guelph|brampton|vaughan|surrey|scarborough|north york|etobicoke)\b")
});
static IL_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(tel aviv|tel aviv-yafo|jerusalem|haifa|herzliya|ramat gan|petah tikva|ra'?anana|beer sheva|beersheba|netanya|rehovot|kfar saba|yokneam|caesarea)\b")
});
static CO_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(bogot[aá]|medell[ií]n|cali|barranquilla|cartagena|bucaramanga)\b")
});
static AR_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(buenos aires|c[oó]rdoba|rosario|mendoza|la plata)\b")
});
static ID_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(jakarta|bandung|surabaya|yogyakarta|bali|denpasar|tangerang|bekasi)\b")
});

static NON_US_CITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(london|dublin|toronto|vancouver|montreal|montréal|ottawa|waterloo|mississauga|markham|kanata|calgary|edmonton|halifax|winnipeg|quebec city|burnaby|kitchener|richmond hill|oakville|saskatoon|regina|saint-laurent|laval|gatineau|kelowna|guelph|brampton|vaughan|surrey|scarborough|north york|etobicoke|edinburgh|manchester|belfast|bristol|glasgow|leeds|sheffield|cardiff|liverpool|nottingham|brighton|guildford|milton keynes|northampton|basildon|knutsford|canary wharf|paris|lyon|marseille|toulouse|berlin|munich|münchen|frankfurt|hamburg|cologne|köln|stuttgart|düsseldorf|dusseldorf|leipzig|dresden|ehningen|karlsruhe|bonn|heidelberg|nuremberg|nürnberg|hannover|bremen|essen|dortmund|mannheim|aachen|freiburg|potsdam|regensburg|ingolstadt|walldorf|amsterdam|rotterdam|utrecht|eindhoven|the hague|zurich|zürich|geneva|genève|basel|lausanne|bern|zug|belgrade|beograd|reykjav[ií]k|moscow|novomoskovsk|saint petersburg|kyiv|kiev|lviv|yerevan|tbilisi|bengaluru|bangalore|hyderabad|mumbai|pune|gurugram|gurgaon|noida|new delhi|delhi|chennai|kolkata|ahmedabad|jaipur|kochi|chandigarh|trivandrum|thiruvananthapuram|indore|coimbatore|nagpur|vadodara|mysuru|mysore|navi mumbai|thane|tokyo|osaka|kyoto|yokohama|fukuoka|seoul|busan|pangyo|suwon|beijing|shanghai|shenzhen|hangzhou|guangzhou|chengdu|nanjing|suzhou|wuhan|taipei|hsinchu|sydney|melbourne|brisbane|perth|adelaide|canberra|auckland|wellington|christchurch|manila|makati|cebu|ho chi minh|hanoi|bangkok|jakarta|bandung|surabaya|yogyakarta|bali|denpasar|tangerang|bekasi|kuala lumpur|penang|karachi|lahore|islamabad|tel aviv|tel aviv-yafo|jerusalem|haifa|herzliya|ramat gan|petah tikva|ra'?anana|beer sheva|beersheba|netanya|rehovot|kfar saba|yokneam|caesarea|abu dhabi|riyadh|doha|cairo|lagos|nairobi|cape town|johannesburg|pretoria|madrid|barcelona|m[aá]laga|seville|sevilla|bilbao|milan|milano|rome|roma|turin|torino|bologna|florence|bolzano|vicenza|lisbon|lisboa|porto|brussels|bruxelles|antwerp|ghent|vienna|wien|graz|prague|praha|brno|budapest|aarhus|copenhagen|københavn|stockholm|gothenburg|göteborg|malm[oö]|oslo|bergen|trondheim|helsinki|espoo|tampere|tallinn|riga|vilnius|bucharest|cluj-napoca|cluj|sofia|athens|thessaloniki|zagreb|ljubljana|bratislava|istanbul|ankara|izmir|warsaw|warszawa|krakow|kraków|wroclaw|wrocław|gdansk|gdańsk|poznan|poznań|buenos aires|c[oó]rdoba|rosario|mendoza|la plata|medell[ií]n|bogot[aá]|cali|barranquilla|cartagena|bucaramanga|s[aã]o paulo|rio de janeiro|belo horizonte|curitiba|porto alegre|florian[oó]polis|mexico city|ciudad de m[eé]xico|cdmx|guadalajara|monterrey|santiago|lima|montevideo|cuautitl[aá]n|tepeji|irapuato|mariscala|jijona|mequinenza|heredia)\b",
    )
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentLocation {
    Us,
    NonUs,
    BareRemote,
    Neutral,
}

fn is_colliding_foreign_city_code(s: &str, code: &str) -> bool {
    match code {
        "DE" => DE_CITY_RE.is_match(s),
        "IN" => IN_CITY_RE.is_match(s),
        "CA" => CA_CITY_RE.is_match(s),
        "IL" => IL_CITY_RE.is_match(s),
        "CO" => CO_CITY_RE.is_match(s),
        "AR" => AR_CITY_RE.is_match(s),
        "ID" => ID_CITY_RE.is_match(s),
        _ => false,
    }
}

fn has_us_state_code(s: &str) -> bool {
    let valid_code = |raw: &str| {
        let upper = raw.to_ascii_uppercase();
        US_STATE_CODES.contains(&upper.as_str()) && !is_colliding_foreign_city_code(s, &upper)
    };
    US_STATE_CODE_AFTER_COMMA_RE
        .captures_iter(s)
        .any(|c| valid_code(&c[1]))
        || US_STATE_CODE_END_UPPER_RE
            .captures_iter(s)
            .any(|c| valid_code(&c[1]))
        || US_STATE_CODE_COMMA_END_CI_RE
            .captures_iter(s)
            .any(|c| valid_code(&c[1]))
}

/// 3+ comma-part locations ending with a lowercase 2-letter non-US ISO code
/// (e.g. SmartRecruiters `"Clayton, VIC, au"`, `"Munich, BY, de"`).
fn has_trailing_lowercase_foreign_iso(s: &str) -> bool {
    let parts: Vec<&str> = s.split(',').map(str::trim).collect();
    if parts.len() < 3 {
        return false;
    }
    let last = parts.last().copied().unwrap_or_default();
    last.len() == 2 && last.bytes().all(|b| b.is_ascii_lowercase()) && last != "us"
}

fn has_ca_province_code(s: &str) -> bool {
    if CAN_PREFIX_RE.is_match(s) || CA_PROVINCE_COMMA_END_CI_RE.is_match(s) {
        return true;
    }
    CA_PROVINCE_UPPER_RE.captures_iter(s).any(|c| {
        let code = &c[1];
        if code == "ON" {
            let after = s[c.get(1).unwrap().end()..].to_ascii_lowercase();
            if after.starts_with("-site") || after.starts_with(" site") {
                return false;
            }
        }
        true
    })
}

fn classify_location_segment(seg: &str) -> SegmentLocation {
    let s = seg.trim();
    if s.is_empty() {
        return SegmentLocation::Neutral;
    }
    if NEGATED_US_RE.is_match(s) {
        return SegmentLocation::NonUs;
    }
    if US_COUNTRY_RE.is_match(s) {
        return SegmentLocation::Us;
    }
    if BARE_WORK_MODEL_RE.is_match(s) {
        return SegmentLocation::BareRemote;
    }
    if has_trailing_lowercase_foreign_iso(s)
        || NON_US_ISO_TRAILING_RE.is_match(s)
        || NON_US_ISO_PREFIX_RE.is_match(s)
        || has_ca_province_code(s)
    {
        return SegmentLocation::NonUs;
    }
    let has_us_compound = US_COMPOUND_NAME_RE.is_match(s);
    let masked = US_COMPOUND_NAME_RE.replace_all(s, " ");
    if NON_US_STRICT_COUNTRY_RE.is_match(&masked) {
        return SegmentLocation::NonUs;
    }
    let has_us_state = has_us_compound || US_STATE_NAME_RE.is_match(s) || has_us_state_code(s);
    if (NON_US_AMBIGUOUS_PLACE_RE.is_match(&masked) || NON_US_CITY_RE.is_match(&masked))
        && !has_us_state
    {
        return SegmentLocation::NonUs;
    }
    if has_us_state {
        return SegmentLocation::Us;
    }
    SegmentLocation::Neutral
}

fn passes_us_segments<'a>(segs: impl Iterator<Item = &'a str>) -> bool {
    let mut has_us_or_neutral = false;
    let mut has_non_us = false;
    for seg in segs {
        match classify_location_segment(seg) {
            SegmentLocation::Us | SegmentLocation::Neutral => has_us_or_neutral = true,
            SegmentLocation::NonUs => has_non_us = true,
            SegmentLocation::BareRemote => {}
        }
    }
    has_us_or_neutral || !has_non_us
}

/// Returns true when a delimited location string has no location (blank) or at least one
/// US-compatible location segment (bare work-model tags like `"Remote"` pass alone, but do
/// not rescue a posting whose only geographic locations are non-US, e.g. `"Remote; Canada"`).
pub fn passes_us_location(locations: &str) -> bool {
    passes_us_segments(
        LOC_SPLIT_RE
            .split(locations)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
}

/// True when one location segment is in the US or names no country at all (`Austin`), and
/// false for non-US places and bare work-model tags (`Remote`, `Hybrid`).
pub fn is_us_or_unplaced_location(segment: &str) -> bool {
    matches!(
        classify_location_segment(segment),
        SegmentLocation::Us | SegmentLocation::Neutral
    ) && !segment.trim().is_empty()
}

pub fn passes_us_locations(locations: &[String]) -> bool {
    passes_us_segments(
        locations
            .iter()
            .flat_map(|s| LOC_SPLIT_RE.split(s))
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn cutoff() -> NaiveDate {
        d("2026-08-01")
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn raw(title: &str) -> RawPosting {
        RawPosting {
            source: "simplify".into(),
            company: "Acme".into(),
            title: title.into(),
            locations: strings(&["San Francisco, CA"]),
            seasons: strings(&["Summer 2027"]),
            degrees: strings(&["Bachelor's"]),
            category: Some("Software".into()),
            posted: Some(d("2026-11-01")),
            url: "https://boards.greenhouse.io/acme/jobs/1".into(),
            active: true,
            is_visible: true,
            source_is_internship: true,
            ..Default::default()
        }
    }

    #[test]
    fn tiers_for_included_roles() {
        let cases: &[(&str, u8)] = &[
            ("Software Engineer Intern", 1),
            ("SWE Intern", 1),
            ("Software Developer Intern", 1),
            ("SDE Intern", 1),
            ("Software Development Engineer Intern", 1),
            ("Software Engineering Internship - Summer 2027", 1),
            ("Engineering Intern", 1),
            ("Technical Intern", 1),
            ("Full Stack Engineer Intern", 2),
            ("Full-Stack Developer Intern", 2),
            ("Fullstack Software Engineer Intern", 2),
            ("Software Engineer Intern, Full Stack", 2),
            ("Forward Deployed Engineer Intern", 3),
            ("FDE Intern", 3),
            ("Forward Deployed Software Engineer, Intern", 3),
            ("Frontend Engineer Intern", 4),
            ("Front-End Developer Intern", 4),
            ("Backend Software Engineer Intern", 4),
            ("Back-End Engineer Intern", 4),
            ("AI Engineer Intern", 4),
            ("AI Software Engineer Intern", 4),
            ("Applied AI Engineer Intern", 4),
            ("GenAI Engineer Intern", 4),
            ("LLM Engineer Intern", 4),
            ("iOS Engineer Intern", 4),
            ("Android Developer Intern", 4),
            ("Mobile Software Engineer Intern", 4),
            ("Infrastructure Engineer Intern", 4),
            ("Platform Engineer Intern", 4),
            ("Cloud Engineer Intern", 4),
            ("Distributed Systems Intern", 4),
            ("Site Reliability Engineer Intern", 4),
            ("SRE Intern", 4),
            ("DevOps Engineer Intern", 4),
            ("Security Engineer Intern", 4),
            ("AppSec Intern", 4),
            ("Product Engineer Intern", 4),
            ("Software Engineer Intern - Machine Learning", 4),
            ("Data Engineer Intern", 5),
            ("Data Engineering Intern", 5),
            ("Data Platform Engineer Intern", 5),
            ("Analytics Engineer Intern", 5),
        ];
        for (title, tier) in cases {
            assert_eq!(classify_role_tier(title, None), Some(*tier), "{title}");
        }
    }

    #[test]
    fn excluded_roles_are_dropped() {
        for title in [
            "Machine Learning Engineer Intern",
            "ML Engineer Intern",
            "AI/ML Engineer Intern",
            "Research Scientist Intern",
            "Research Intern",
            "AI Research Intern",
            "AI Scientist Intern",
            "Deep Learning Intern",
            "NLP Intern",
            "Computer Vision Intern",
            "Applied Scientist Intern",
            "Data Scientist Intern",
            "Data Science Intern",
            "Quantitative Researcher Intern",
            "Quant Trader Intern",
            "QA Engineer Intern",
            "Quality Assurance Intern",
            "SDET Intern",
            "Software Engineer in Test Intern",
            "Software Development Engineer in Test Intern",
            "Software Test Engineer Intern",
            "IT Support Intern",
            "Help Desk Intern",
            "Technical Support Intern",
            "Hardware Engineer Intern",
            "Mechanical Engineering Intern",
            "Electrical Engineer Intern",
            "Firmware Engineer Intern",
            "ASIC Design Intern",
            "FPGA Engineer Intern",
            "PCB Design Intern",
            "Civil Engineering Intern",
            "Chemical Engineer Intern",
            "Robotics Hardware Intern",
            "SoC Engineering Intern",
            "Data Center Silicon Hardware Engineering Intern",
            "Product Manager Intern",
            "Program Manager Intern",
            "Technical Program Manager Intern",
            "UX Designer Intern",
            "UI/UX Design Intern",
            "Product Design Intern",
            "Marketing Intern",
            "Sales Analyst Intern",
            "Sales Data Analytics Intern",
            "Salesforce Marketing Intern",
            "Salesforce Product Owner Intern",
            "Workday HR Intern",
            "Finance Intern",
            "PR & Communications Intern",
            "Legal Intern",
            "HR Intern",
            "Recruiting Intern",
            "Operations Intern",
            "Business Analyst Intern",
            "Data Analyst Intern",
            "Compliance Intern",
            "Security Guard Intern",
            "Cloud Kitchen Intern",
            "Summer 2027 Intern",
        ] {
            assert_eq!(
                classify_role_tier(title, None),
                None,
                "{title} must be dropped"
            );
        }
    }

    #[test]
    fn tracks_for_expanded_non_swe_roles() {
        let cases: &[(&str, Option<&str>, u8, RoleTrack)] = &[
            // Traditional SWE
            ("Software Engineer Intern", None, 1, RoleTrack::Swe),
            ("Full Stack Engineer Intern", None, 2, RoleTrack::Swe),
            ("Backend Software Engineer Intern", None, 4, RoleTrack::Swe),
            ("AI Software Engineer Intern", None, 4, RoleTrack::Swe),
            // Forward Deployed only; implementation / integration roles are not FDE.
            ("Forward Deployed Engineer Intern", None, 3, RoleTrack::Fde),
            ("FDE Intern", Some("AI/ML/Data"), 3, RoleTrack::Fde),
            (
                "AI Implementation Intern",
                Some("Software"),
                4,
                RoleTrack::Enterprise,
            ),
            (
                "Integration Engineer Intern",
                Some("Software"),
                4,
                RoleTrack::Swe,
            ),
            // Sales / Solutions Engineering
            ("Sales Engineer Intern", None, 3, RoleTrack::Solutions),
            ("Pre-Sales Engineer Intern", None, 3, RoleTrack::Solutions),
            ("Solutions Engineer Co-op", Some("Software"), 3, RoleTrack::Solutions),
            ("Solutions Architect Intern", None, 3, RoleTrack::Solutions),
            ("AI Solutions Architect Intern", None, 3, RoleTrack::Solutions),
            ("Data Solution Engineer Intern", Some("AI/ML/Data"), 3, RoleTrack::Solutions),
            ("Associate Solutions Engineer Intern - Data Warehouse", Some("AI/ML/Data"), 3, RoleTrack::Solutions),
            ("Customer Engineer Intern", None, 3, RoleTrack::Solutions),
            ("Solutions Engineer Intern", Some("Product"), 3, RoleTrack::Solutions),
            // Enterprise Systems (SAP, Salesforce, Workday, Oracle, ServiceNow, ERP)
            ("Salesforce Developer Intern", None, 4, RoleTrack::Enterprise),
            ("IT Salesforce Engineering Intern", None, 4, RoleTrack::Enterprise),
            ("IT Workday Technical Intern", None, 4, RoleTrack::Enterprise),
            ("Workday Integration Intern", None, 4, RoleTrack::Enterprise),
            ("Workday Analyst Intern", None, 4, RoleTrack::Enterprise),
            ("SAP Programming/ABAP Intern", None, 4, RoleTrack::Enterprise),
            ("SAP Consultant Intern", None, 4, RoleTrack::Enterprise),
            (
                "ServiceNow Developer Intern",
                None,
                4,
                RoleTrack::Enterprise,
            ),
            (
                "Intern Application Developer - Oracle",
                None,
                4,
                RoleTrack::Swe,
            ),
            ("Oracle ERP Intern", None, 4, RoleTrack::Enterprise),
            (
                "Software Engineer Enterprise Systems Intern",
                Some("Software"),
                4,
                RoleTrack::Swe,
            ),
            (
                "Cloud ERP Implementation Intern",
                None,
                4,
                RoleTrack::Enterprise,
            ),
            // Cloud / DevOps / Infrastructure & Data Center Ops
            ("Cloud Engineer Intern", None, 4, RoleTrack::CloudDevops),
            ("Software Engineer Intern - Cloud", None, 4, RoleTrack::Swe),
            ("DevOps Engineer Intern", None, 4, RoleTrack::CloudDevops),
            ("Site Reliability Engineer Intern", None, 4, RoleTrack::CloudDevops),
            ("SRE Intern", None, 4, RoleTrack::CloudDevops),
            ("Infrastructure Engineer Intern", None, 4, RoleTrack::CloudDevops),
            ("Platform Engineer Intern", None, 4, RoleTrack::CloudDevops),
            ("System Administrator Intern", None, 4, RoleTrack::CloudDevops),
            ("Network Engineer Intern", None, 4, RoleTrack::CloudDevops),
            ("Data Center Infrastructure Engineer Intern", Some("Hardware"), 4, RoleTrack::CloudDevops),
            ("Data Center Operations Intern", None, 4, RoleTrack::CloudDevops),
            ("Data Center Technician Intern", None, 4, RoleTrack::CloudDevops),
            // Cybersecurity (SOC Analyst, Security Engineer, GRC)
            ("Security Engineer Intern", None, 4, RoleTrack::Cybersecurity),
            ("Cybersecurity Intern", None, 4, RoleTrack::Cybersecurity),
            ("AppSec Intern", None, 4, RoleTrack::Cybersecurity),
            ("Information Security Analyst Intern", None, 4, RoleTrack::Cybersecurity),
            ("SOC Analyst Intern", None, 4, RoleTrack::Cybersecurity),
            ("Cybersecurity SOC Intern", None, 4, RoleTrack::Cybersecurity),
            ("GRC Intern", None, 4, RoleTrack::Cybersecurity),
            ("GRC Analyst Intern", None, 4, RoleTrack::Cybersecurity),
            ("Security Compliance Intern", None, 4, RoleTrack::Cybersecurity),
            ("Software Engineer Intern - Platform Security", None, 4, RoleTrack::Cybersecurity),
            // Data / Analytics Engineering
            ("Data Engineer Intern", Some("AI/ML/Data"), 5, RoleTrack::DataEng),
            ("Analytics Engineer Intern", Some("AI/ML/Data"), 5, RoleTrack::DataEng),
            ("Data Platform Engineer Intern", None, 5, RoleTrack::DataEng),
            ("Business Intelligence Engineer Intern", Some("AI/ML/Data"), 5, RoleTrack::DataEng),
        ];
        for (title, cat, tier, track) in cases {
            assert_eq!(
                classify_role(title, *cat),
                Some((*tier, *track)),
                "{title} ({cat:?})"
            );
        }
    }

    /// Misclassifications reported from real scans.
    #[test]
    fn four_track_taxonomy_fixes_reported_titles() {
        let cases: &[(&str, &str, RoleTrack)] = &[
            // Explicit Software Engineer / Developer titles stay SWE whatever the team.
            (
                "ByteDance",
                "Software Engineer Intern (Infrastructure Distributed Storage)",
                RoleTrack::Swe,
            ),
            (
                "Acme",
                "Software Engineer Intern - Cloud Infrastructure",
                RoleTrack::Swe,
            ),
            (
                "Acme",
                "Software Development Engineer Intern, DevOps",
                RoleTrack::Swe,
            ),
            (
                "Acme",
                "Software Engineer Intern - Platform",
                RoleTrack::Swe,
            ),
            ("Acme", "Cloud Software Engineer Intern", RoleTrack::Swe),
            (
                "Acme",
                "Software Engineer Intern, AI Infrastructure",
                RoleTrack::Swe,
            ),
            (
                "Acme",
                "Software Developer Intern - Data Platform",
                RoleTrack::Swe,
            ),
            ("Acme", "SWE Intern, Security", RoleTrack::Swe),
            (
                "Oracle",
                "Application Developer Intern - Oracle",
                RoleTrack::Swe,
            ),
            ("Acme", "Applications Developer Intern", RoleTrack::Swe),
            (
                "Anthropic",
                "Member of Technical Staff Intern",
                RoleTrack::Swe,
            ),
            ("Acme", "Technology Intern", RoleTrack::Swe),
            ("Acme", "Tech Intern", RoleTrack::Swe),
            ("Acme", "Software Consultant Intern", RoleTrack::Swe),
            ("Acme", "Implementation Engineer Intern", RoleTrack::Swe),
            // FDE is Forward Deployed only.
            (
                "Palantir",
                "Forward Deployed Software Engineer, Internship",
                RoleTrack::Fde,
            ),
            ("Ramp", "FDE Intern", RoleTrack::Fde),
            (
                "Acme",
                "Forward Deployed AI Engineer Intern",
                RoleTrack::Fde,
            ),
            // Dedicated non-SWE infrastructure titles.
            ("Acme", "Cloud Engineer Intern", RoleTrack::CloudDevops),
            (
                "Acme",
                "Site Reliability Engineering Intern",
                RoleTrack::CloudDevops,
            ),
            (
                "Acme",
                "Infrastructure Engineer Intern",
                RoleTrack::CloudDevops,
            ),
            ("Acme", "Network Engineer Intern", RoleTrack::CloudDevops),
            // Named security tracks, including security software engineering.
            (
                "Acme",
                "Security Software Engineer Intern",
                RoleTrack::Cybersecurity,
            ),
            ("Acme", "SOC Analyst Intern", RoleTrack::Cybersecurity),
            ("Acme", "GRC Analyst Intern", RoleTrack::Cybersecurity),
        ];
        let filters = FiltersConfig::default();
        for (company, title, track) in cases {
            assert_eq!(infer_role_track(title), *track, "{company}: {title}");
            let mut posting = raw(title);
            posting.company = (*company).into();
            let meta = filter_posting(&posting, &filters)
                .unwrap_or_else(|| panic!("{company}: {title} must be kept"));
            assert_eq!(meta.role_track, *track, "{company}: {title}");
        }

        // Generic implementation / integration titles are not FDE: they land on opt-in tracks.
        for (company, title, track) in [
            (
                "Amway",
                "Technology Integration Solutions Intern",
                RoleTrack::Enterprise,
            ),
            (
                "Boise Cascade",
                "Data Integration Intern",
                RoleTrack::DataEng,
            ),
            (
                "Clean Harbors",
                "System Implementation Intern",
                RoleTrack::Enterprise,
            ),
        ] {
            assert_eq!(infer_role_track(title), track, "{company}: {title}");
            assert_eq!(classify_role(title, None).map(|(_, t)| t), Some(track));
        }
        // "Forward Deployed" without an engineering word is not an FDE role.
        assert_eq!(
            classify_role("Forward Deployed Strategist Intern", None),
            None
        );
        // IT help desk stays out even though "tech" is in the title.
        assert_eq!(classify_role("IT Tech Support Intern", None), None);
        assert_eq!(classify_role("Help Desk Technology Intern", None), None);
        // A Member of Technical Staff listing from an internship-only source is not senior.
        assert!(passes_level_and_degree(
            "Member of Technical Staff",
            &[],
            true
        ));
        assert!(!passes_level_and_degree(
            "Staff Software Engineer",
            &[],
            true
        ));
    }

    #[test]
    fn default_filter_keeps_four_tracks_and_opt_in_tracks_need_enabling() {
        let filters = FiltersConfig::default();
        let all: Vec<String> = RoleTrack::ALL
            .iter()
            .map(|t| t.as_str().to_string())
            .collect();
        let opt_in: &[(&str, RoleTrack)] = &[
            ("Data Engineer Intern", RoleTrack::DataEng),
            ("Analytics Engineer Intern", RoleTrack::DataEng),
            ("Sales Engineer Intern", RoleTrack::Solutions),
            ("Solutions Architect Intern", RoleTrack::Solutions),
            ("Salesforce Developer Intern", RoleTrack::Enterprise),
            ("SAP Consultant Intern", RoleTrack::Enterprise),
            (
                "Technology Integration Solutions Intern",
                RoleTrack::Enterprise,
            ),
        ];
        for (title, track) in opt_in {
            let p = raw(title);
            assert!(filter_posting(&p, &filters).is_none(), "{title} is opt-in");
            let kept = filter_posting_with_tracks(&p, &filters, &all)
                .unwrap_or_else(|| panic!("{title} is kept with all tracks"));
            assert_eq!(kept.role_track, *track, "{title}");
            let only = vec![track.as_str().to_string()];
            assert!(
                filter_posting_with_tracks(&p, &filters, &only).is_some(),
                "{title}"
            );
        }

        let swe = raw("Software Engineer Intern");
        let only_cloud = vec!["cloud_devops".to_string()];
        assert!(filter_posting_with_tracks(&swe, &filters, &only_cloud).is_none());
        assert!(
            filter_posting_with_tracks(&raw("DevOps Engineer Intern"), &filters, &only_cloud)
                .is_some()
        );
        // Loose keys work, and a list naming no known track keeps the defaults.
        let loose = vec!["Cloud".to_string(), "security".to_string()];
        assert_eq!(
            enabled_role_tracks(&loose),
            [RoleTrack::CloudDevops, RoleTrack::Cybersecurity]
        );
        assert_eq!(enabled_role_tracks(&[]), DEFAULT_TRACKS);
        assert_eq!(enabled_role_tracks(&["bogus".to_string()]), DEFAULT_TRACKS);
        assert!(filter_posting_with_tracks(&swe, &filters, &[]).is_some());
        let defaults: Vec<String> = crate::settings::default_enabled_tracks();
        assert_eq!(enabled_role_tracks(&defaults), DEFAULT_TRACKS);
    }

    #[test]
    fn explicit_swe_overrides_soft_exclusions() {
        assert_eq!(
            classify_role_tier("Embedded Software Engineer Intern", None),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("Robotics Software Engineer Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Software Engineer Intern, Research Infrastructure", None),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("Machine Learning Infrastructure Engineer Intern", None),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("Software Engineer Intern - Trading Systems", None),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("Software Engineer Intern - Financial Products", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Salesforce Developer Intern", None),
            Some(4)
        );
        assert_eq!(classify_role_tier("Robotics Software Co-op", None), Some(1));
        assert_eq!(classify_role_tier("UX Engineer Intern", None), Some(4));
        assert_eq!(
            classify_role_tier("Web Design/Development Intern", None),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("AI Developer Intern - Finance", None),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("Application Programmer Analyst Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Animation & Cinematic Tools Engineering Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Software Engineer Industrial Placement", None),
            Some(1)
        );
    }

    /// Regressions found by running the filter over the live Simplify 2027 listings.
    #[test]
    fn real_listing_regressions() {
        // Role nouns are only overridden by core SWE titles, not by domain keywords.
        assert_eq!(
            classify_role_tier(
                "Student Researcher - AI Foundation Models Infrastructure",
                None
            ),
            None
        );
        assert_eq!(
            classify_role_tier("Site Reliability Engineering Metrics Analyst Intern", None),
            None
        );
        assert_eq!(
            classify_role_tier("Research Engineer Intern - Core Platform", None),
            None
        );
        // Bank technology analyst programs are SWE internships.
        assert_eq!(
            classify_role_tier(
                "Technology Summer Analyst Intern - Application Development",
                None
            ),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Summer Analyst Intern - Americas - Engineering", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Technology Analyst Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Summer Analyst Intern - Multiple Teams", None),
            None
        );
        // R&D is engineering, not research science.
        assert_eq!(
            classify_role_tier("Research and Development Engineer Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("R&D Software Engineer Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Research and Development Intern", Some("Software")),
            Some(1)
        );
        // IT-prefixed titles are IT, even in Simplify's Software category.
        assert_eq!(
            classify_role_tier("IT Back Office Co-op", Some("Software")),
            None
        );
        assert_eq!(
            classify_role_tier("IT Software Engineer Intern", None),
            Some(1)
        );
        // UK "Industrial Placement" means internship, not industrial engineering.
        assert_eq!(
            classify_role_tier("Analytics Engineer Industrial Placement Intern", None),
            Some(5)
        );
        assert_eq!(
            classify_role_tier("Industrial Engineering Intern", None),
            None
        );
        assert_eq!(
            classify_role_tier(
                "Competitive Intelligence Undergraduate Intern",
                Some("Software")
            ),
            None
        );
        assert_eq!(
            classify_role_tier("AI Product Operator Intern", Some("Software")),
            None
        );
    }

    /// US intern roles the 7-track refactor dropped: narrower track phrases stopped matching
    /// "cloud services" / "infrastructure deployment" / "security automation", and the hardware
    /// gate stopped honoring AI engineering titles.
    #[test]
    fn multi_track_refactor_regressions_stay_restored() {
        let filters = FiltersConfig::default();
        let restored: &[(&str, &str, &str, RoleTrack)] = &[
            ("General Dynamics Information Technology", "Cloud Services Intern", "Chantilly, VA", RoleTrack::CloudDevops),
            ("General Dynamics Information Technology", "Summer 2027 Cloud Services Internship", "Chantilly, VA", RoleTrack::CloudDevops),
            ("Tencent", "Cloud Media Services Intern", "Palo Alto, CA", RoleTrack::CloudDevops),
            ("Juniper Networks", "Infrastructure Deployment Automation Intern", "Bloomington, MN", RoleTrack::CloudDevops),
            ("MITRE", "Critical Infrastructure Protection Intern", "McLean, VA", RoleTrack::CloudDevops),
            ("Data Systems Analysts", "Critical Infrastructure Protection Engineer Co-op", "Charlottesville, VA", RoleTrack::CloudDevops),
            ("Navy Federal", "Associate Intern, Security Automation", "Vienna, VA", RoleTrack::Cybersecurity),
            ("Astera Labs", "Applied AI Engineer Intern - Silicon Engineering", "San Jose, CA", RoleTrack::Swe),
            ("onsemi", "Manufacturing AI Engineering Intern", "Hopewell Junction, NY", RoleTrack::Swe),
            // Same root cause, found by replaying earlier accepted titles.
            ("Shure", "Cloud Applications Development Intern", "Niles, IL", RoleTrack::CloudDevops),
        ];
        assert_eq!(
            classify_role("Cloud Administrator Intern", None),
            Some((4, RoleTrack::CloudDevops))
        );
        for (company, title, location, track) in restored {
            assert_eq!(
                classify_role(title, None),
                Some((4, *track)),
                "{company}: {title}"
            );
            assert_eq!(infer_role_track(title), *track, "{company}: {title}");
            let mut posting = raw(title);
            posting.company = (*company).into();
            posting.locations = strings(&[location]);
            let meta = filter_posting(&posting, &filters)
                .unwrap_or_else(|| panic!("{company}: {title} must be kept"));
            assert_eq!(
                (meta.role_tier, meta.role_track),
                (4, *track),
                "{company}: {title}"
            );
        }

        for title in [
            "Security Guard Intern",
            "Cloud Kitchen Intern",
            "Green Infrastructure Maintenance Flex Intern",
            "Hardware Engineering Intern - Infrastructure Solutions Group",
            "SoC Engineering Intern",
            "Data Center Silicon Hardware Engineering Intern",
            "Materials Solutions Engineer Intern",
            // An AI topic is not an AI engineering role: hardware still wins.
            "Hardware Engineer Intern - LLM Accelerators",
            "Hardware Design Intern - GenAI",
        ] {
            assert_eq!(classify_role(title, None), None, "{title} must be dropped");
            let mut posting = raw(title);
            posting.category = None;
            assert!(
                filter_posting(&posting, &filters).is_none(),
                "{title} must be dropped"
            );
        }
    }

    /// False positives found in `swe` by a live scan: civil, transportation, water, power-grid,
    /// plant and controls internships at engineering firms, and roles open only to returning
    /// interns.
    #[test]
    fn civil_power_controls_and_returning_only_roles_are_dropped() {
        let filters = FiltersConfig::default();
        let dropped: &[(&str, &str)] = &[
            ("Sargent & Lundy", "Substation Engineering Intern - Grid (Summer 2027)"),
            ("Sargent & Lundy", "Transmission & Distribution Engineering Intern - Grid (Summer 2027)"),
            ("Sargent & Lundy", "Instrumentation & Controls Engineering Intern - Energy & Industrial (Summer 2027)"),
            ("HNTB", "Intern Engineer: Bridge Design – Summer 2027"),
            ("HNTB", "Intern Engineer: Bridge Inspection – Summer 2027"),
            ("HNTB", "Co-op Engineer: Track Design/Rail - Spring/Summer 2027"),
            ("HNTB", "Design Build Intern Engineer - Summer 2027"),
            ("HNTB", "Intern Engineer: Highway and Traffic - Summer 2027"),
            ("HNTB", "Intern Engineer - Summer 2027 - Central Division (For Current/Former HNTB Interns Only)"),
            ("HNTB", "Returning Intern Engineer - Summer 2027 (For current/former HNTB Interns Only)"),
            ("HNTB", "Strategic Technology Intern – Summer 2027- SED Division (For Current/Former HNTB Interns Only)"),
            ("HNTB", "WED - 2027 New Grad Engineer I (For Current & Recent HNTB Interns Only)"),
            ("STV", "Roadway Engineering Intern"),
            ("AECOM", "Roadway Engineering Intern"),
            ("Patel, Greene & Associates", "Roadway Engineer Intern"),
            ("STV", "Transit/Rail Engineering Intern - Summer 2027"),
            ("Jacobs", "Water/ Wastewater Engineering Intern"),
            ("RS&H", "Traffic Engineering Intern"),
            ("Dematic", "Controls Engineering Intern"),
            ("Hatch", "Controls & Automation Engineering Intern"),
            ("Johnson Controls", "Controls Systems Engineer Intern"),
            ("Packaging Corporation of America", "Plant Optimization Engineer INTERN"),
            ("Corsair", "Industrial and Systems Engineering Intern"),
            ("Acme", "Industrial & Systems Engineering Intern"),
            ("Emerson", "Project Engineering Co-op"),
            ("GE Vernova", "Project Engineer Intern - Summer 2027"),
            ("Leidos", "Power Delivery Engineering Intern"),
            ("Base Power", "Power Systems Engineering Intern"),
            ("Coffman Engineers", "Fire Protection Engineering Intern"),
            ("Walter P Moore", "Engineering Intern - Water Resources"),
        ];
        for (company, title) in dropped {
            let mut posting = raw(title);
            posting.company = (*company).into();
            assert!(
                filter_posting(&posting, &filters).is_none(),
                "{company}: {title} must be dropped"
            );
            assert_eq!(reclassify_saved_title(title), None, "{company}: {title}");
        }

        // Software and security work at the same firms, or in the same domains, stays.
        #[rustfmt::skip]
        let kept: &[(&str, &str, RoleTrack)] = &[
            ("Sargent & Lundy", "Software Engineer Intern - Summer 2027", RoleTrack::Swe),
            ("Sargent & Lundy", "AI & Automation Intern", RoleTrack::Swe),
            ("Sargent & Lundy", "Cyber Security Intern (Summer 2027)", RoleTrack::Cybersecurity),
            ("HNTB", "Technology Intern", RoleTrack::Swe),
            ("Progress Rail", "Software Engineer Intern, Advanced Rail Technology", RoleTrack::Swe),
            ("Rivian", "Software Engineer Intern - Vehicle Controls", RoleTrack::Swe),
            ("ByteDance", "Software Engineer Intern (Traffic Infrastructure) - 2027 Summer", RoleTrack::Swe),
            ("Boston Dynamics", "Software Intern, Controls — Logistics Robotics", RoleTrack::Swe),
            ("BETA Technologies", "Software, Controls & Autonomy Intern", RoleTrack::Swe),
            ("Jbtm", "Software/Controls Engineering Intern", RoleTrack::Swe),
            ("Tevora", "Cybersecurity Internship Summer 2027 - Systems and Organizations Controls (SOC)", RoleTrack::Cybersecurity),
        ];
        for (company, title, track) in kept {
            let mut posting = raw(title);
            posting.company = (*company).into();
            let meta = filter_posting(&posting, &filters)
                .unwrap_or_else(|| panic!("{company}: {title} must be kept"));
            assert_eq!(meta.role_track, *track, "{company}: {title}");
        }
        // HNTB's "Technology Intern" is settled by Decision-1 with the company in view.
        assert!(is_ambiguous_role_title("Technology Intern"));

        // Only the returning-intern restriction is rejected, not every mention of interns.
        assert!(passes_level_and_degree(
            "Intern Engineer - Summer 2027 - Central Division",
            &[],
            false
        ));
        assert!(passes_level_and_degree(
            "Software Engineer Intern (Open to Returning and New Interns)",
            &[],
            false
        ));
    }

    /// Rows already in `postings.csv` are judged on their title alone.
    #[test]
    fn saved_rows_are_reclassified_by_the_current_rules() {
        let cases: &[(&str, Option<RoleTrack>)] = &[
            // Explicit Software Engineer titles that older rules left on `cloud_devops`.
            ("Software Engineer Intern (AI Infra Compute) - 2027 Summer", Some(RoleTrack::Swe)),
            ("Software Engineer Intern, Infrastructure", Some(RoleTrack::Swe)),
            ("Internship, SI Software Engineer, Core Infrastructure (Summer 2027)", Some(RoleTrack::Swe)),
            ("Software Engineer, Internship - Production Infrastructure", Some(RoleTrack::Swe)),
            ("Intern Application Developer - Oracle - 2027", Some(RoleTrack::Swe)),
            // Generic integration titles are not FDE.
            ("Technology Integration Solutions Intern, Summer 2027 (REQ#43549)", Some(RoleTrack::Enterprise)),
            // The source's internship guarantee and Software category are assumed.
            ("Software Engineer", Some(RoleTrack::Swe)),
            ("Summer 2027 Intern", Some(RoleTrack::Swe)),
            ("Senior Software Engineer", None),
            ("Substation Engineering Intern - Grid (Summer 2027)", None),
            ("Returning Toll Technology Intern - Summer 2027 (For Current/Former HNTB Interns Only)", None),
            ("Marketing Intern", None),
        ];
        for (title, track) in cases {
            assert_eq!(
                reclassify_saved_title(title).map(|(_, t)| t),
                *track,
                "{title}"
            );
        }
    }

    #[test]
    fn category_gates() {
        assert_eq!(
            classify_role_tier("Hardware Systems Intern", Some("Hardware")),
            None
        );
        assert_eq!(
            classify_role_tier("Systems Engineer Intern", Some("Hardware")),
            None
        );
        assert_eq!(
            classify_role_tier("Software Engineer Intern", Some("Hardware")),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Technical Intern", Some("Product")),
            None
        );
        assert_eq!(
            classify_role_tier("Full Stack Engineer Intern", Some("Product")),
            Some(2)
        );
        assert_eq!(
            classify_role_tier("Quantitative Developer Intern", Some("Quant")),
            None
        );
        assert_eq!(
            classify_role_tier("Quantitative Developer Intern", None),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Software Engineer Intern", Some("Quant")),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("AI Engineer Intern", Some("AI/ML/Data")),
            Some(4)
        );
        assert_eq!(
            classify_role_tier("Data Engineer Intern", Some("AI/ML/Data")),
            Some(5)
        );
        assert_eq!(
            classify_role_tier("Software Engineer Intern", Some("AI/ML/Data")),
            Some(1)
        );
        assert_eq!(
            classify_role_tier("Machine Learning Engineer Intern", Some("AI/ML/Data")),
            None
        );
        assert_eq!(classify_role_tier("AI Intern", Some("AI/ML/Data")), None);
        assert_eq!(
            classify_role_tier("Engineering Intern", Some("AI/ML/Data")),
            None
        );
        // Seasonal-only titles still pass when the source says it's a Software role.
        assert_eq!(
            classify_role_tier("Summer 2027 Intern", Some("Software")),
            Some(1)
        );
    }

    #[test]
    fn level_requires_intern_or_internship_source() {
        assert!(passes_level_and_degree(
            "Software Engineer Intern",
            &[],
            false
        ));
        assert!(passes_level_and_degree(
            "Software Engineering Internship",
            &[],
            false
        ));
        assert!(passes_level_and_degree(
            "Software Engineer Co-op",
            &[],
            false
        ));
        assert!(passes_level_and_degree(
            "Software Engineer (Coop)",
            &[],
            false
        ));
        assert!(passes_level_and_degree(
            "Student Software Engineer",
            &[],
            false
        ));
        assert!(passes_level_and_degree(
            "Undergrad Software Engineer",
            &[],
            false
        ));
        assert!(passes_level_and_degree("Software Engineer", &[], true));
        assert!(!passes_level_and_degree("Software Engineer", &[], false));
        assert!(!passes_level_and_degree(
            "Senior Software Engineer",
            &[],
            true
        ));
        assert!(!passes_level_and_degree("Software Engineer II", &[], true));
        assert!(!passes_level_and_degree(
            "Software Engineer, New Grad",
            &[],
            true
        ));
        assert!(!passes_level_and_degree(
            "Returning New Grad Software Engineer I - For Current/Previous HNTB Interns ONLY",
            &[],
            true
        ));
        assert!(!passes_level_and_degree("Staff Engineer", &[], true));
        assert!(!passes_level_and_degree("Engineering Manager", &[], true));
        assert!(!passes_level_and_degree("Tech Lead", &[], true));
        assert!(!passes_level_and_degree(
            "Software Engineer (Full-Time)",
            &[],
            true
        ));
        assert!(passes_level_and_degree(
            "New Grad / Intern Software Engineer",
            &[],
            false
        ));
    }

    #[test]
    fn rejects_phd_and_masters_only() {
        for title in [
            "PhD Software Engineer Intern",
            "Software Engineer Intern (Ph.D.)",
            "Doctoral Intern - Software",
            "Postdoc Software Intern",
            "Software Engineer Intern - MS/PhD",
            "Software Engineer Intern (Master's Only)",
            "Masters Software Engineering Intern",
            "MBA Intern",
            "Graduate Student Software Intern",
        ] {
            assert!(!passes_level_and_degree(title, &[], true), "{title}");
        }
        for title in [
            "Software Engineer Intern - BS/MS/PhD",
            "Software Engineer Intern (Bachelor's/Master's)",
            "Undergraduate or PhD Software Intern",
            "Mastercard Software Engineer Intern",
        ] {
            assert!(passes_level_and_degree(title, &[], true), "{title}");
        }
    }

    #[test]
    fn degrees_field_rejects_grad_only() {
        let t = "Software Engineer Intern";
        assert!(!passes_level_and_degree(t, &strings(&["PhD"]), true));
        assert!(!passes_level_and_degree(
            t,
            &strings(&["Master's", "PhD"]),
            true
        ));
        assert!(passes_level_and_degree(
            t,
            &strings(&["Bachelor's", "Master's", "PhD"]),
            true
        ));
        assert!(passes_level_and_degree(t, &strings(&["Bachelor's"]), true));
        assert!(passes_level_and_degree(t, &strings(&["Associate's"]), true));
        assert!(passes_level_and_degree(t, &[], true));
    }

    #[test]
    fn seasons_keep_summer_fall_2027_only() {
        let c = cutoff();
        let keep =
            |seasons: &[&str], title: &str| filter_seasons(&strings(seasons), title, None, None, c);
        assert_eq!(
            keep(&["Summer 2027"], "SWE Intern"),
            Some(strings(&["Summer 2027"]))
        );
        assert_eq!(
            keep(&["Fall 2027"], "SWE Intern"),
            Some(strings(&["Fall 2027"]))
        );
        assert_eq!(
            keep(&["Autumn 2027"], "SWE Intern"),
            Some(strings(&["Fall 2027"]))
        );
        assert_eq!(
            keep(&["Spring 2027", "Summer 2027"], "SWE Intern"),
            Some(strings(&["Summer 2027"]))
        );
        assert_eq!(
            keep(&[], "SWE Intern - Summer 2027"),
            Some(strings(&["Summer 2027"]))
        );
        assert_eq!(
            keep(&[], "SWE Intern (Summer/Fall 2027)"),
            Some(strings(&["Summer 2027", "Fall 2027"]))
        );
        assert_eq!(
            keep(&[], "Software Co-op (May - August 2027)"),
            Some(strings(&["Summer 2027"]))
        );
        assert_eq!(
            keep(&["Fall 2027 Co-op"], "Software Co-op"),
            Some(strings(&["Fall 2027"]))
        );
        assert_eq!(
            keep(&[], "SWE Intern Summer '27"),
            Some(strings(&["Summer 2027"]))
        );
        assert_eq!(
            keep(&[], "2027 Software Engineering Intern"),
            Some(strings(&["2027"]))
        );
        assert_eq!(
            keep(&[], "Software Engineering Co-op 2027"),
            Some(strings(&["Co-op 2027"]))
        );

        assert_eq!(keep(&["Spring 2027"], "SWE Intern"), None);
        assert_eq!(keep(&["Winter 2027"], "SWE Intern"), None);
        assert_eq!(keep(&["Winter 2027", "Spring 2027"], "SWE Co-op"), None);
        assert_eq!(keep(&["Summer 2026"], "SWE Intern"), None);
        assert_eq!(keep(&["Fall 2026"], "SWE Intern"), None);
        assert_eq!(keep(&["Spring 2026"], "SWE Intern"), None);
        assert_eq!(keep(&["Summer 2025"], "SWE Intern"), None);
        assert_eq!(keep(&["Spring 2028"], "SWE Intern"), None);
        assert_eq!(keep(&[], "Spring 2027 Software Co-op"), None);
        // Explicit out-of-window season is not rescued by a bare year in the title.
        assert_eq!(keep(&["Spring 2027"], "SWE Intern 2027"), None);
        // "Summer of 2027" still parses; distant season words don't bind to a year.
        assert_eq!(
            keep(&[], "SWE Intern, Summer of 2027"),
            Some(strings(&["Summer 2027"]))
        );
        assert_eq!(
            keep(&[], "Spring Boot Developer Intern 2027"),
            Some(strings(&["2027"]))
        );
    }

    #[test]
    fn posting_specific_terms_override_generic_tracker_labels() {
        let seasons = strings(&["Summer 2027"]);
        for title in [
            "Software Engineering Co-op - Spring 2027",
            "Winter Software Engineering Intern",
            "2027 Spring SWE Intern",
            "2026 Summer Intern - Software",
            "SWE Intern - Winter '27",
            "Fall 2026 & Winter 2027 Intern",
        ] {
            assert_eq!(
                filter_seasons(&seasons, title, None, None, cutoff()),
                None,
                "{title}"
            );
        }
        for title in [
            "Spring/Summer 2027 Intern",
            "SWE Intern - Grad Year: Spring 2028",
        ] {
            assert_eq!(
                filter_seasons(&seasons, title, None, None, cutoff()),
                Some(seasons.clone())
            );
        }
        assert!(!passes_level_and_degree(
            "Software Development Intern Apprentice",
            &[],
            true
        ));
    }

    #[test]
    fn seasonless_postings_use_date_cutoff() {
        let c = cutoff();
        let unspecified = Some(strings(&["unspecified"]));
        for na in [
            &["N/A"][..],
            &["Not specified"],
            &["Rolling"],
            &["unspecified"],
            &[""],
            &[],
        ] {
            assert_eq!(
                filter_seasons(&strings(na), "SWE Intern", Some(d("2026-09-15")), None, c),
                unspecified
            );
            assert_eq!(
                filter_seasons(&strings(na), "SWE Intern", Some(d("2026-03-01")), None, c),
                None
            );
        }
        // Updated after cutoff rescues an old posted date.
        assert_eq!(
            filter_seasons(
                &[],
                "SWE Intern",
                Some(d("2026-03-01")),
                Some(d("2026-08-01")),
                c
            ),
            unspecified
        );
        // No dates at all (ATS boards) -> keep as unspecified...
        assert_eq!(
            filter_seasons(&strings(&["N/A"]), "SWE Intern", None, None, c),
            unspecified
        );
        // ...unless the title carries an old year.
        assert_eq!(filter_seasons(&[], "SWE Intern 2026", None, None, c), None);
        assert_eq!(filter_seasons(&[], "SWE Intern 2025", None, None, c), None);
        // Graduation years are not seasons.
        assert_eq!(
            filter_seasons(&[], "SWE Intern (Class of 2028)", None, None, c),
            unspecified
        );
        assert_eq!(
            filter_seasons(&[], "SWE Intern for 2029 grads", None, None, c),
            unspecified
        );
    }

    #[test]
    fn filter_posting_us_only_and_international_toggle() {
        let all_locs = FiltersConfig {
            us_only: false,
            ..FiltersConfig::default()
        };
        let us_only = FiltersConfig::default();
        assert!(us_only.us_only);

        for loc in [
            "London, UK",
            "London, U.K.",
            "Remote in U.K.",
            "Toronto, ON, Canada",
            "Toronto, CA",
            "Vancouver, CA",
            "Vancouver, bc",
            "Toronto - ON",
            "CAN-ON-Toronto",
            "Mississauga, ON",
            "CAN Kanata, ON",
            "Ontario, Canada",
            "Toronto, Ontario",
            "New Brunswick, Canada",
            "Bangalore, India",
            "Bengaluru, IN",
            "Hyderabad, IN",
            "Bengaluru, KA, in",
            "Berlin, Germany",
            "Berlin, DE",
            "Munich, DE",
            "Munich, BY, de",
            "Tel Aviv, IL",
            "Bogotá, CO",
            "Buenos Aires, AR",
            "Jakarta, ID",
            "Clayton, VIC, au",
            "Bayan Lepas, Pulau Pinang, my",
            "Dublin, IE",
            "Dublin",
            "Paris, FR",
            "San Jose, CR",
            "São Paulo, Brazil",
            "Tokyo, Japan",
            "Sydney, Australia",
            "Remote in Canada",
            "Remote; Canada",
            "Remote; Toronto, ON, Canada",
            "London, UK; Remote",
            "Hybrid; Berlin, Germany",
            "Remote - EU",
            "Remote - Non-US",
            "Outside the US",
            "Paris",
        ] {
            let mut p = raw("Software Engineer Intern");
            p.locations = strings(&[loc]);
            assert!(
                filter_posting(&p, &all_locs).is_some(),
                "us_only=false must keep {loc:?}"
            );
            assert!(
                filter_posting(&p, &us_only).is_none(),
                "us_only=true must drop {loc:?}"
            );
        }

        for loc in [
            "San Francisco, CA",
            "New York, NY",
            "Albuquerque, New Mexico",
            "Remote - New England",
            "New Brunswick, NJ",
            "New Brunswick, New Jersey",
            "Ontario, CA",
            "Ontario, California",
            "Ontario, OR",
            "Panama City, FL",
            "Dublin, OH",
            "Dublin, CA",
            "Waterloo, IA",
            "waterloo, ia",
            "Waterloo IA",
            "Berlin, NH",
            "Warsaw, IN",
            "Moscow, ID",
            "Vancouver, WA",
            "Paris, TX",
            "London, OH",
            "Melbourne, FL",
            "Cambridge, MA",
            "Albion, IN, us",
            "US, CA, Santa Clara",
            "US-NY-New York",
            "SAN FRANCISCO, CA - ON-SITE",
            "Remote",
            "Remote - US",
            "Remote - U.S.",
            "Remote - U.S.A.",
            "Remote - US / Canada",
            "Remote in U.S. / Canada",
            "San Francisco, CA / Toronto, Canada",
            "New York, NY / London, UK",
            "Toronto, Canada; San Francisco, CA",
            "Remote; Toronto, ON; New York, NY",
            "Remote; San Francisco, CA",
            "Remote - North America",
            "United States",
            "Austin",
            "",
        ] {
            let mut p = raw("Software Engineer Intern");
            p.locations = if loc.is_empty() {
                vec![]
            } else {
                strings(&[loc])
            };
            assert!(
                filter_posting(&p, &us_only).is_some(),
                "us_only=true must keep {loc:?}"
            );
        }

        // Multi-element locations slice mirrors single-string delimited behavior.
        assert!(!passes_us_locations(&strings(&["Remote", "Canada"])));
        assert!(!passes_us_locations(&strings(&["London, UK", "Remote"])));
        assert!(passes_us_locations(&strings(&[
            "Remote",
            "Toronto, ON",
            "San Francisco, CA"
        ])));
        assert!(passes_us_locations(&strings(&["Remote"])));
    }

    #[test]
    fn filter_posting_end_to_end() {
        let filters = FiltersConfig::default();

        let meta = filter_posting(&raw("SWE Intern"), &filters).unwrap();
        assert_eq!(meta.role_tier, 1);
        assert_eq!(meta.normalized_seasons, strings(&["Summer 2027"]));
        assert!(!meta.remote);

        let mut remote = raw("Full Stack Engineer Intern");
        remote.locations = strings(&["Remote - US"]);
        let meta = filter_posting(&remote, &filters).unwrap();
        assert_eq!(meta.role_tier, 2);
        assert!(meta.remote);

        let mut inactive = raw("SWE Intern");
        inactive.active = false;
        assert!(filter_posting(&inactive, &filters).is_none());

        let mut hidden = raw("SWE Intern");
        hidden.is_visible = false;
        assert!(filter_posting(&hidden, &filters).is_none());

        let mut blank_company = raw("SWE Intern");
        blank_company.company = "  ".into();
        assert!(filter_posting(&blank_company, &filters).is_none());

        assert!(filter_posting(&raw("Machine Learning Engineer Intern"), &filters).is_none());
        assert!(filter_posting(&raw("Senior Software Engineer"), &filters).is_none());

        let mut phd = raw("Software Engineer Intern");
        phd.degrees = strings(&["PhD"]);
        assert!(filter_posting(&phd, &filters).is_none());

        let mut spring = raw("Software Engineer Intern");
        spring.seasons = strings(&["Spring 2027"]);
        assert!(filter_posting(&spring, &filters).is_none());

        let mut seasonless_recent = raw("Software Engineer Intern");
        seasonless_recent.seasons = strings(&["N/A"]);
        seasonless_recent.posted = Some(d("2026-10-01"));
        assert_eq!(
            filter_posting(&seasonless_recent, &filters)
                .unwrap()
                .normalized_seasons,
            strings(&["unspecified"])
        );

        let mut seasonless_old = seasonless_recent.clone();
        seasonless_old.posted = Some(d("2026-05-01"));
        assert!(filter_posting(&seasonless_old, &filters).is_none());

        // Title-less level signal is fine when the source guarantees internships.
        let mut ats = raw("Software Engineer");
        ats.source_is_internship = true;
        assert!(filter_posting(&ats, &filters).is_some());
        ats.source_is_internship = false;
        assert!(filter_posting(&ats, &filters).is_none());
    }

    fn posting(company: &str, title: &str) -> Posting {
        let (role_tier, role_track) = classify_role(title, None).expect("kept by the rules");
        Posting {
            id: format!("{company}|{title}"),
            company: company.into(),
            title: title.into(),
            role_tier,
            role_track: role_track.as_str().into(),
            ..Default::default()
        }
    }

    fn tracks(postings: &[Posting]) -> Vec<(String, String)> {
        postings
            .iter()
            .map(|p| (p.title.clone(), p.role_track.clone()))
            .collect()
    }

    #[test]
    fn broad_titles_are_flagged_for_the_tie_breaker() {
        for title in [
            "Technology Intern",
            "Tech Intern - Summer 2027",
            "Summer 2027 Engineering Intern",
            "Engineering Internship Program",
            "Software Consultant Intern",
            "Technology Integration Solutions Intern",
            "System Implementation Intern",
            "Implementation Engineer Intern",
        ] {
            assert!(is_ambiguous_role_title(title), "{title}");
        }
        for title in [
            "Software Engineer Intern",
            "Forward Deployed Engineer Intern",
            "Cloud Engineer Intern",
            "Technology Analyst Intern",
            "Data Integration Intern",
            "Security Engineering Intern",
        ] {
            assert!(!is_ambiguous_role_title(title), "{title}");
        }
        // Years, seasons, requisition numbers and intern boilerplate are filler too.
        for title in [
            "Engineering Intern 2029",
            "Engineering Intern (REQ 48213)",
            "Summer '27 Engineering Co-op",
        ] {
            assert!(is_ambiguous_role_title(title), "{title}");
        }

        // One key per company and role: the season wording never splits it, the company does.
        let key = role_decision_key("HNTB", "Engineering Intern");
        assert_eq!(key, "hntb|engineering");
        for title in [
            "Engineering Intern - Summer 2027",
            "Summer 2027 Engineering Internship",
            "Engineering Co-op (Fall 2026 / Spring 2027)",
            "Undergraduate Engineering Intern Program",
        ] {
            assert_eq!(role_decision_key("HNTB", title), key, "{title}");
        }
        assert_eq!(
            role_decision_key("HNTB Corporation", "Engineering Intern"),
            key
        );
        assert_ne!(role_decision_key("Stripe", "Engineering Intern"), key);
        assert_ne!(role_decision_key("HNTB", "Technology Intern"), key);
        assert_eq!(
            role_decision_key("Acme", "Tech Intern - Summer 2027"),
            role_decision_key("Acme", "tech intern summer 2027")
        );
    }

    #[tokio::test]
    async fn tie_breaker_asks_once_per_title_and_caches_answers() {
        use crate::pipeline::test_support::{choices, serve};
        let mock = serve(|body| {
            let state = body["state"].as_str().unwrap_or_default();
            let answer = if state.contains("Engineering Intern") {
                ("role_track", NON_TARGET_TRACK, 0.9)
            } else if state.contains("Implementation Engineer") {
                ("role_track", "solutions", 0.8)
            } else if state.contains("Software Consultant") {
                ("role_track", "cloud_devops", 0.3)
            } else {
                ("role_track", "swe", 0.95)
            };
            (200, choices(&[answer]))
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let defaults = crate::settings::default_enabled_tracks();
        let mut applied = posting("Boeing", "Engineering Intern");
        applied.status = "applied".into();
        let mut postings = vec![
            posting("Walmart", "Technology Intern"),
            posting("Target", "Technology Intern"),
            posting("Boeing", "Engineering Intern"),
            applied,
            posting("Acme", "Implementation Engineer Intern"),
            posting("Credera", "Software Consultant Intern"),
            posting("Acme", "Software Engineer Intern"),
        ];
        let warnings = refine_ambiguous_role_tracks(
            &mut postings,
            Some(&mock.client),
            None,
            dir.path(),
            &defaults,
        )
        .await;
        assert!(warnings.is_empty(), "{warnings:?}");
        // One call per company and broad title (the applied Boeing posting shares one); the
        // explicit SWE title is never sent.
        let requests = mock.requests();
        assert_eq!(requests.len(), 5);
        assert!(requests
            .iter()
            .all(|r| r["model"] == "google/gemini-decision-2"));
        for company in ["Walmart", "Target"] {
            assert!(
                requests.iter().any(|r| r["state"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("Company: {company}\n"))),
                "{company}"
            );
        }
        assert_eq!(
            tracks(&postings),
            [
                ("Technology Intern".to_string(), "swe".to_string()),
                ("Technology Intern".into(), "swe".into()),
                // Non-target, but applied postings are never removed.
                ("Engineering Intern".into(), "swe".into()),
                // Low confidence: the rule-based track stays.
                ("Software Consultant Intern".into(), "swe".into()),
                ("Software Engineer Intern".into(), "swe".into()),
            ],
            "non-target and disabled-track postings are removed"
        );
        assert_eq!(postings[2].status, "applied");

        let cache = RoleDecisionCache::load(dir.path()).unwrap();
        assert_eq!(cache.titles.len(), 5);
        assert_eq!(cache.titles["walmart|technology"].track, "swe");
        assert_eq!(cache.titles["credera|software consultant"].confidence, 0.3);

        // A second pass is answered from the cache, and opting into Solutions keeps the
        // implementation role on that track.
        let mut again = vec![posting("Acme", "Implementation Engineer Intern")];
        let all: Vec<String> = RoleTrack::ALL
            .iter()
            .map(|t| t.as_str().to_string())
            .collect();
        let warnings = refine_ambiguous_role_tracks(
            &mut again,
            Some(&mock.client),
            Some("other/model"),
            dir.path(),
            &all,
        )
        .await;
        assert!(warnings.is_empty());
        assert_eq!(
            mock.requests().len(),
            5,
            "cached titles are not asked again"
        );
        assert_eq!(
            tracks(&again),
            [("Implementation Engineer Intern".into(), "solutions".into())]
        );
        assert_eq!(again[0].role_tier, 3);
    }

    /// "Engineering Intern" is civil work at HNTB and software at Stripe: each company gets its
    /// own answer, asked once for every season's wording of the title.
    #[tokio::test]
    async fn tie_breaker_judges_a_broad_title_by_the_company_posting_it() {
        use crate::pipeline::test_support::{choices, serve};
        let mock = serve(|body| {
            let state = body["state"].as_str().unwrap_or_default();
            let track = if state.contains("Company: HNTB\n") {
                NON_TARGET_TRACK
            } else {
                "swe"
            };
            (200, choices(&[("role_track", track, 0.9)]))
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        // An answer saved under the old title-only key no longer decides anything.
        std::fs::write(
            RoleDecisionCache::path(dir.path()),
            r#"{"engineering intern": {"track": "swe", "confidence": 0.9}}"#,
        )
        .unwrap();
        let tagged =
            |company: &str, title: &str, company_type: &str, industry: &str, at: &str| Posting {
                company_type: company_type.into(),
                industry: industry.into(),
                locations: at.into(),
                ..posting(company, title)
            };
        #[rustfmt::skip]
        let mut postings = vec![
            tagged("HNTB", "Engineering Intern - Summer 2027", "other", "manufacturing_industrial", "Kansas City, MO"),
            tagged("HNTB", "Summer 2027 Engineering Internship", "", "", "Chicago, IL"),
            tagged("Stripe", "Engineering Intern", "big_tech_ai_quant", "banking_fintech", "Chicago, IL"),
        ];
        let defaults = crate::settings::default_enabled_tracks();
        let warnings = refine_ambiguous_role_tracks(
            &mut postings,
            Some(&mock.client),
            None,
            dir.path(),
            &defaults,
        )
        .await;
        assert!(warnings.is_empty(), "{warnings:?}");

        let states: Vec<String> = mock
            .requests()
            .iter()
            .map(|r| r["state"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(states.len(), 2, "{states:?}");
        let hntb = states.iter().find(|s| s.contains("Company: HNTB")).unwrap();
        assert_eq!(
            hntb.as_str(),
            "Internship title: Engineering Intern - Summer 2027\n\
             Also posted as: Summer 2027 Engineering Internship\n\
             Company: HNTB\n\
             Company industry: Manufacturing, automotive, industrial equipment, logistics, construction.\n\
             Locations: Kansas City, MO | Chicago, IL\n"
        );
        let stripe = states
            .iter()
            .find(|s| s.contains("Company: Stripe"))
            .unwrap();
        assert!(
            stripe.contains("Company type: Big Tech / FAANG-scale company"),
            "{stripe}"
        );
        assert!(!stripe.contains("HNTB"), "{stripe}");

        assert_eq!(
            tracks(&postings),
            [("Engineering Intern".to_string(), "swe".to_string())]
        );
        let saved = std::fs::read_to_string(RoleDecisionCache::path(dir.path())).unwrap();
        let saved: BTreeMap<String, serde_json::Value> = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            saved.keys().collect::<Vec<_>>(),
            ["hntb|engineering", "stripe|engineering"]
        );
        assert_eq!(saved["hntb|engineering"]["track"], NON_TARGET_TRACK);
    }

    #[tokio::test]
    async fn tie_breaker_falls_back_without_a_usable_client() {
        use crate::pipeline::test_support::{rate_limited, serve, unavailable_client};
        let dir = tempfile::tempdir().unwrap();
        let defaults = crate::settings::default_enabled_tracks();
        let fresh = || {
            vec![
                posting("Walmart", "Technology Intern"),
                posting("Boeing", "Engineering Intern"),
                posting("Acme", "Software Engineer Intern"),
            ]
        };
        let rule_based = tracks(&fresh());

        // No client: nothing is asked and nothing is said.
        let mut postings = fresh();
        let warnings =
            refine_ambiguous_role_tracks(&mut postings, None, None, dir.path(), &defaults).await;
        assert!(warnings.is_empty());
        assert_eq!(tracks(&postings), rule_based);

        // Unavailable client: one warning, rule-based tracks kept, nothing cached.
        let mut postings = fresh();
        let warnings = refine_ambiguous_role_tracks(
            &mut postings,
            Some(&unavailable_client()),
            None,
            dir.path(),
            &defaults,
        )
        .await;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("2 broad title(s)"), "{warnings:?}");
        assert!(warnings[0].contains("not set"), "{warnings:?}");
        assert_eq!(tracks(&postings), rule_based);
        assert!(!RoleDecisionCache::path(dir.path()).exists());

        // Rate limited: one warning, the scan carries on with rule-based tracks.
        let mock = serve(|_| rate_limited()).await;
        let mut postings = fresh();
        let warnings = refine_ambiguous_role_tracks(
            &mut postings,
            Some(&mock.client),
            None,
            dir.path(),
            &defaults,
        )
        .await;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("rate limited"), "{warnings:?}");
        assert_eq!(tracks(&postings), rule_based);
    }

    #[test]
    fn team_size_filter() {
        assert!(passes_team_size(Some(10), 10, 150));
        assert!(passes_team_size(Some(150), 10, 150));
        assert!(!passes_team_size(Some(9), 10, 150));
        assert!(!passes_team_size(Some(151), 10, 150));
        assert!(passes_team_size(None, 10, 150));
    }
}
