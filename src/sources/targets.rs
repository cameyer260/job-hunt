//! Target-company watchlist: employers to scan directly on their own ATS boards, and to route
//! into Company Outreach when they show no open internships.
//!
//! The list lives in `targets.json` in the tracker directory. It is seeded from
//! [`default_target_companies`] on first use and is the user's to edit afterwards.
//!
//! Every seeded `ats` + `board` pair was probed live (Dec 2026) against the vendor's public API
//! and returned HTTP 200 with a non-empty, well-formed job list whose sample postings belonged to
//! the named employer. Employers whose careers site runs an ATS this crate cannot read (Taleo,
//! SuccessFactors, iCIMS, Brassring, UKG, Dayforce, ADP, Eightfold, custom sites) or whose board
//! did not verify cleanly are seeded with an empty `ats` and `board`: they are never fetched, so
//! they cannot produce 404 noise, and they always appear in `zero_posting_targets`.

use crate::http::HttpClient;
use crate::models::{RawPosting, SourceResult, SourceStatus};
use crate::pipeline::filter::passes_level_and_degree;
use crate::sources::ats::{fetch_company_ats, SUPPORTED_ATS};
use anyhow::{Context, Result};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use tokio::sync::Semaphore;

pub const TARGETS_FILE: &str = "targets.json";

/// Boards scanned at once.
const MAX_CONCURRENT_TARGETS: usize = 6;
/// Workday answers HTTP 429 per client IP across every tenant, so fewer of those run at once.
const MAX_CONCURRENT_WORKDAY: usize = 2;

pub const COMPANY_TYPES: &[&str] = &[
    "fortune_500_enterprise",
    "midsize_b2b_saas",
    "it_consulting",
    "startup",
    "big_tech_ai_quant",
    "other",
];

pub const INDUSTRIES: &[&str] = &[
    "aerospace",
    "defense",
    "banking_fintech",
    "insurance",
    "healthcare_biotech",
    "retail_consumer",
    "manufacturing_industrial",
    "energy_utilities",
    "telecom_hardware",
    "b2b_saas",
    "ai_devtools",
    "cybersecurity",
    "it_consulting",
    "gov_ed",
    "other",
];

fn default_true() -> bool {
    true
}

fn default_other() -> String {
    "other".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetCompany {
    pub name: String,
    /// One of [`SUPPORTED_ATS`], or empty for an outreach-only employer.
    #[serde(default)]
    pub ats: String,
    /// The ATS board slug or URL, in any form [`fetch_company_ats`] accepts. Empty when
    /// outreach-only.
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub website: String,
    /// Metro, e.g. `St. Louis, MO`.
    #[serde(default)]
    pub city: String,
    /// One of [`COMPANY_TYPES`].
    #[serde(default = "default_other")]
    pub company_type: String,
    /// One of [`INDUSTRIES`].
    #[serde(default = "default_other")]
    pub industry: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl TargetCompany {
    /// The `SourceResult` name and posting `source` this target's board scan uses.
    pub fn source_name(&self) -> String {
        format!("ats:{}", self.name)
    }

    fn ats_key(&self) -> String {
        self.ats.trim().to_ascii_lowercase()
    }

    /// Has a board to fetch. An empty `ats` or `board` marks an outreach-only employer.
    pub fn has_board(&self) -> bool {
        !self.ats.trim().is_empty() && !self.board.trim().is_empty()
    }

    pub fn has_supported_ats(&self) -> bool {
        SUPPORTED_ATS.contains(&self.ats_key().as_str())
    }
}

type SeedRow = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

/// `(name, ats, board, website, city, company_type, industry)`.
#[rustfmt::skip]
const SEED: &[SeedRow] = &[
    ("Enterprise Mobility", "", "", "enterprisemobility.com", "St. Louis, MO", "fortune_500_enterprise", "retail_consumer"),
    ("Mastercard", "workday", "mastercard.wd1.myworkdayjobs.com/CorporateCareers", "mastercard.com", "O'Fallon, MO", "fortune_500_enterprise", "banking_fintech"),
    ("Centene", "workday", "centene.wd5.myworkdayjobs.com/Centene_External", "centene.com", "St. Louis, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("World Wide Technology", "", "", "wwt.com", "St. Louis, MO", "it_consulting", "it_consulting"),
    ("Bayer", "workday", "bayer.wd103.myworkdayjobs.com/Bayer_External_Career_Site", "bayer.com", "Creve Coeur, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("Boeing", "workday", "boeing.wd1.myworkdayjobs.com/EXTERNAL_CAREERS", "boeing.com", "Berkeley, MO", "fortune_500_enterprise", "aerospace"),
    ("Ameren", "workday", "ameren.wd1.myworkdayjobs.com/External", "ameren.com", "St. Louis, MO", "fortune_500_enterprise", "energy_utilities"),
    ("Edward Jones", "oracle_hcm", "edwardjones-iaynqy.fa.ocs.oraclecloud.com/CX_1001", "edwardjones.com", "St. Louis, MO", "fortune_500_enterprise", "banking_fintech"),
    ("BJC HealthCare", "", "", "bjc.org", "St. Louis, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("Reinsurance Group of America", "workday", "rgare.wd1.myworkdayjobs.com/Careers", "rgare.com", "Chesterfield, MO", "fortune_500_enterprise", "insurance"),
    ("Spire", "", "", "spireenergy.com", "St. Louis, MO", "fortune_500_enterprise", "energy_utilities"),
    ("Maritz", "workday", "maritz.wd1.myworkdayjobs.com/Maritz", "maritz.com", "Fenton, MO", "other", "other"),
    ("Stifel", "", "", "stifel.com", "St. Louis, MO", "fortune_500_enterprise", "banking_fintech"),
    ("Perficient", "oracle_hcm", "fa-etqd-saasfaprod1.fa.ocs.oraclecloud.com/CX_1", "perficient.com", "St. Louis, MO", "it_consulting", "it_consulting"),
    ("Emerson", "oracle_hcm", "hdjq.fa.us2.oraclecloud.com/CX_1", "emerson.com", "St. Louis, MO", "fortune_500_enterprise", "manufacturing_industrial"),
    ("Peabody", "", "", "peabodyenergy.com", "St. Louis, MO", "fortune_500_enterprise", "energy_utilities"),
    ("Energizer Holdings", "", "", "energizerholdings.com", "St. Louis, MO", "fortune_500_enterprise", "retail_consumer"),
    ("Post Holdings", "", "", "postholdings.com", "St. Louis, MO", "fortune_500_enterprise", "retail_consumer"),
    ("Bunzl Distribution", "", "", "bunzldistribution.com", "St. Louis, MO", "other", "retail_consumer"),
    ("Caleres", "", "", "caleres.com", "St. Louis, MO", "other", "retail_consumer"),
    ("Mercy", "workday", "mercy.wd1.myworkdayjobs.com/mercycareers", "mercy.net", "Chesterfield, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("SSM Health", "workday", "ssmh.wd115.myworkdayjobs.com/ssmhealth", "ssmhealth.com", "St. Louis, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("Cigna / Evernorth", "workday", "cigna.wd5.myworkdayjobs.com/cignacareers", "thecignagroup.com", "St. Louis, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("Equifax", "workday", "equifax.wd5.myworkdayjobs.com/External", "equifax.com", "St. Louis, MO", "fortune_500_enterprise", "banking_fintech"),
    ("Charter Communications", "", "", "spectrum.com", "St. Louis, MO", "fortune_500_enterprise", "telecom_hardware"),
    ("Commerce Bank", "workday", "commercebank.wd1.myworkdayjobs.com/CommerceJobs", "commercebank.com", "Kansas City, MO", "fortune_500_enterprise", "banking_fintech"),
    ("U.S. Bank", "workday", "usbank.wd1.myworkdayjobs.com/US_Bank_Careers", "usbank.com", "St. Louis, MO", "fortune_500_enterprise", "banking_fintech"),
    ("Nestlé Purina PetCare", "", "", "purina.com", "St. Louis, MO", "fortune_500_enterprise", "retail_consumer"),
    ("Belden", "", "", "belden.com", "St. Louis, MO", "fortune_500_enterprise", "telecom_hardware"),
    ("MiTek", "workday", "mii.wd5.myworkdayjobs.com/MiTekInterns", "mii.com", "Chesterfield, MO", "other", "manufacturing_industrial"),
    ("Capacity", "rippling", "capacity", "capacity.com", "St. Louis, MO", "startup", "ai_devtools"),
    ("Balto", "rippling", "balto", "balto.ai", "St. Louis, MO", "startup", "ai_devtools"),
    ("Nerdy (Varsity Tutors)", "", "", "nerdy.com", "St. Louis, MO", "midsize_b2b_saas", "gov_ed"),
    ("Uncomn", "", "", "uncomn.com", "St. Louis, MO", "it_consulting", "it_consulting"),
    ("Graybar", "workday", "graybar.wd1.myworkdayjobs.com/Careers", "graybar.com", "St. Louis, MO", "fortune_500_enterprise", "telecom_hardware"),
    ("Olin", "workday", "olin.wd108.myworkdayjobs.com/Careers", "olin.com", "Clayton, MO", "fortune_500_enterprise", "manufacturing_industrial"),
    ("Washington University in St. Louis", "workday", "wustl.wd1.myworkdayjobs.com/External", "wustl.edu", "St. Louis, MO", "other", "gov_ed"),
    ("Saint Louis University", "workday", "slu.wd5.myworkdayjobs.com/Careers", "slu.edu", "St. Louis, MO", "other", "gov_ed"),
    ("Ascension", "oracle_hcm", "ibpcjb.fa.ocs.oraclecloud.com/CX_1004", "ascension.org", "St. Louis, MO", "fortune_500_enterprise", "healthcare_biotech"),
    ("Block (Square)", "greenhouse", "block", "block.xyz", "St. Louis, MO", "big_tech_ai_quant", "banking_fintech"),
    ("Federal Reserve Banks (St. Louis & Kansas City Fed)", "workday", "rb.wd5.myworkdayjobs.com/FRS", "federalreserve.gov", "St. Louis, MO", "other", "gov_ed"),
    ("Daugherty Business Solutions", "", "", "daugherty.com", "St. Louis, MO", "it_consulting", "it_consulting"),
    ("Veterans United Home Loans", "workday", "veteransunited.wd1.myworkdayjobs.com/VUHL", "veteransunited.com", "Columbia, MO", "other", "banking_fintech"),
    ("Garmin", "", "", "garmin.com", "Olathe, KS", "fortune_500_enterprise", "telecom_hardware"),
    ("Netsmart", "workday", "ntst.wd1.myworkdayjobs.com/careers", "ntst.com", "Overland Park, KS", "midsize_b2b_saas", "healthcare_biotech"),
    ("T-Mobile", "workday", "tmobile.wd1.myworkdayjobs.com/External", "t-mobile.com", "Overland Park, KS", "fortune_500_enterprise", "telecom_hardware"),
    ("H&R Block", "", "", "hrblock.com", "Kansas City, MO", "fortune_500_enterprise", "banking_fintech"),
    ("UMB Financial", "workday", "umb.wd1.myworkdayjobs.com/UMBExternal", "umb.com", "Kansas City, MO", "fortune_500_enterprise", "banking_fintech"),
    ("Evergy", "", "", "evergy.com", "Kansas City, MO", "fortune_500_enterprise", "energy_utilities"),
    ("Burns & McDonnell", "", "", "burnsmcd.com", "Kansas City, MO", "other", "energy_utilities"),
    ("Black & Veatch", "", "", "bv.com", "Overland Park, KS", "other", "energy_utilities"),
    ("Lockton", "", "", "lockton.com", "Kansas City, MO", "other", "insurance"),
    ("C2FO", "", "", "c2fo.com", "Leawood, KS", "midsize_b2b_saas", "banking_fintech"),
    ("PayIt", "greenhouse", "payit", "payitgov.com", "Kansas City, MO", "startup", "b2b_saas"),
    ("SS&C Technologies", "workday", "ssctech.wd1.myworkdayjobs.com/ssctechnologies", "ssctech.com", "Kansas City, MO", "fortune_500_enterprise", "banking_fintech"),
    ("Hallmark Cards", "", "", "hallmark.com", "Kansas City, MO", "other", "retail_consumer"),
    ("Shamrock Trading Corporation", "", "", "shamrocktradingcorp.com", "Overland Park, KS", "midsize_b2b_saas", "b2b_saas"),
    ("Children's Mercy Kansas City", "", "", "childrensmercy.org", "Kansas City, MO", "other", "healthcare_biotech"),
    ("The University of Kansas Health System", "workday", "kansashealthsystem.wd115.myworkdayjobs.com/careers", "kansashealthsystem.com", "Kansas City, KS", "other", "healthcare_biotech"),
    ("Seaboard", "", "", "seaboardcorp.com", "Merriam, KS", "fortune_500_enterprise", "manufacturing_industrial"),
    ("ArcBest", "", "", "arcb.com", "Fort Smith, AR", "fortune_500_enterprise", "other"),
    ("OPENLANE (BacklotCars)", "workday", "openlane.wd115.myworkdayjobs.com/OPENLANE_Careers", "openlane.com", "Kansas City, MO", "midsize_b2b_saas", "b2b_saas"),
    ("Oracle Health", "oracle_hcm", "eeho.fa.us2.oraclecloud.com/CX_45001", "oracle.com/health", "Kansas City, MO", "big_tech_ai_quant", "healthcare_biotech"),
    ("HNTB", "workday", "hntb.wd5.myworkdayjobs.com/hntb_careers", "hntb.com", "Kansas City, MO", "other", "other"),
    ("American Century Investments", "workday", "americancentury.wd5.myworkdayjobs.com/AmericanCenturyInvestments", "americancentury.com", "Kansas City, MO", "other", "banking_fintech"),
    ("QTS Data Centers", "workday", "qtsdatacenters.wd5.myworkdayjobs.com/qts", "qtsdatacenters.com", "Overland Park, KS", "other", "telecom_hardware"),
    ("Cyderes", "lever", "cyderes", "cyderes.com", "Kansas City, MO", "midsize_b2b_saas", "cybersecurity"),
    ("Lead Bank", "ashby", "leadbank", "lead.bank", "Kansas City, MO", "startup", "banking_fintech"),
    ("Torch.AI", "", "", "torch.ai", "Leawood, KS", "startup", "ai_devtools"),
    ("Spring Venture Group", "smartrecruiters", "SpringVentureGroup1", "springventuregroup.com", "Kansas City, MO", "midsize_b2b_saas", "insurance"),
    ("Discover Financial", "", "", "discover.com", "Riverwoods, IL", "fortune_500_enterprise", "banking_fintech"),
    ("Capital One", "workday", "capitalone.wd12.myworkdayjobs.com/Capital_One", "capitalone.com", "Chicago, IL", "fortune_500_enterprise", "banking_fintech"),
    ("Allstate", "workday", "allstate.wd5.myworkdayjobs.com/allstate_careers", "allstate.com", "Northbrook, IL", "fortune_500_enterprise", "insurance"),
    ("State Farm", "", "", "statefarm.com", "Bloomington, IL", "fortune_500_enterprise", "insurance"),
    ("Morningstar", "workday", "morningstar.wd5.myworkdayjobs.com/Morningstar", "morningstar.com", "Chicago, IL", "midsize_b2b_saas", "banking_fintech"),
    ("W.W. Grainger", "", "", "grainger.com", "Lake Forest, IL", "fortune_500_enterprise", "manufacturing_industrial"),
    ("Motorola Solutions", "workday", "motorolasolutions.wd5.myworkdayjobs.com/Careers", "motorolasolutions.com", "Chicago, IL", "fortune_500_enterprise", "telecom_hardware"),
    ("CME Group", "workday", "cmegroup.wd1.myworkdayjobs.com/cme_careers", "cmegroup.com", "Chicago, IL", "fortune_500_enterprise", "banking_fintech"),
    ("Northern Trust", "workday", "ntrs.wd1.myworkdayjobs.com/northerntrust", "northerntrust.com", "Chicago, IL", "fortune_500_enterprise", "banking_fintech"),
    ("CNA Financial", "workday", "cna.wd1.myworkdayjobs.com/CNA_Careers", "cna.com", "Chicago, IL", "fortune_500_enterprise", "insurance"),
    ("Sprout Social", "greenhouse", "sproutsocial", "sproutsocial.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("Relativity", "", "", "relativity.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("G2", "ashby", "G2", "g2.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("Paylocity", "", "", "paylocity.com", "Schaumburg, IL", "midsize_b2b_saas", "b2b_saas"),
    ("ActiveCampaign", "lever", "activecampaign", "activecampaign.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("Enova", "greenhouse", "enova", "enova.com", "Chicago, IL", "midsize_b2b_saas", "banking_fintech"),
    ("Grubhub", "workday", "wonder.wd1.myworkdayjobs.com/Grubhub_Careers", "grubhub.com", "Chicago, IL", "midsize_b2b_saas", "retail_consumer"),
    ("Cameo", "", "", "cameo.com", "Chicago, IL", "startup", "retail_consumer"),
    ("Avant", "", "", "avant.com", "Chicago, IL", "midsize_b2b_saas", "banking_fintech"),
    ("Uptake", "", "", "uptake.com", "Chicago, IL", "midsize_b2b_saas", "ai_devtools"),
    ("Tempus AI", "workday", "tempus.wd5.myworkdayjobs.com/Tempus_Careers", "tempus.com", "Chicago, IL", "midsize_b2b_saas", "healthcare_biotech"),
    ("ShipBob", "greenhouse", "shipbobinc", "shipbob.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("FourKites", "greenhouse", "fourkites", "fourkites.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("project44", "greenhouse", "project44", "project44.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("PayPal (Braintree)", "workday", "paypal.wd1.myworkdayjobs.com/jobs", "paypal.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Slalom", "", "", "slalom.com", "Chicago, IL", "it_consulting", "it_consulting"),
    ("West Monroe", "", "", "westmonroe.com", "Chicago, IL", "it_consulting", "it_consulting"),
    ("Protiviti", "workday", "roberthalf.wd1.myworkdayjobs.com/ProtivitiNA", "protiviti.com", "Chicago, IL", "it_consulting", "it_consulting"),
    ("RSM US", "workday", "rsm.wd1.myworkdayjobs.com/RSMCareers", "rsmus.com", "Chicago, IL", "it_consulting", "it_consulting"),
    ("CGI", "", "", "cgi.com", "Fairfax, VA", "it_consulting", "it_consulting"),
    ("Accenture", "workday", "accenture.wd103.myworkdayjobs.com/AccentureCareers", "accenture.com", "Chicago, IL", "it_consulting", "it_consulting"),
    ("CDW", "", "", "cdw.com", "Vernon Hills, IL", "fortune_500_enterprise", "it_consulting"),
    ("Zebra Technologies", "workday", "zebra.wd501.myworkdayjobs.com/Zebra_careers", "zebra.com", "Lincolnshire, IL", "fortune_500_enterprise", "telecom_hardware"),
    ("Baxter International", "workday", "baxter.wd1.myworkdayjobs.com/baxter", "baxter.com", "Deerfield, IL", "fortune_500_enterprise", "healthcare_biotech"),
    ("Abbott", "workday", "abbott.wd5.myworkdayjobs.com/abbottcareers", "abbott.com", "Abbott Park, IL", "fortune_500_enterprise", "healthcare_biotech"),
    ("AbbVie", "smartrecruiters", "AbbVie", "abbvie.com", "North Chicago, IL", "fortune_500_enterprise", "healthcare_biotech"),
    ("Walgreens", "", "", "walgreens.com", "Deerfield, IL", "fortune_500_enterprise", "retail_consumer"),
    ("McDonald's", "", "", "mcdonalds.com", "Chicago, IL", "fortune_500_enterprise", "retail_consumer"),
    ("United Airlines", "workday", "united.wd108.myworkdayjobs.com/United_Airlines", "united.com", "Chicago, IL", "fortune_500_enterprise", "other"),
    ("Caterpillar", "workday", "cat.wd5.myworkdayjobs.com/CaterpillarCareers", "caterpillar.com", "Irving, TX", "fortune_500_enterprise", "manufacturing_industrial"),
    ("John Deere", "", "", "deere.com", "Moline, IL", "fortune_500_enterprise", "manufacturing_industrial"),
    ("C.H. Robinson", "workday", "chrobinson.wd5.myworkdayjobs.com/CHRobinson", "chrobinson.com", "Chicago, IL", "fortune_500_enterprise", "b2b_saas"),
    ("Target", "workday", "target.wd5.myworkdayjobs.com/targetcareers", "target.com", "Minneapolis, MN", "fortune_500_enterprise", "retail_consumer"),
    ("Best Buy", "", "", "bestbuy.com", "Richfield, MN", "fortune_500_enterprise", "retail_consumer"),
    ("Progressive", "", "", "progressive.com", "Mayfield Village, OH", "fortune_500_enterprise", "insurance"),
    ("Nationwide", "workday", "nationwide.wd1.myworkdayjobs.com/Nationwide_Career", "nationwide.com", "Columbus, OH", "fortune_500_enterprise", "insurance"),
    ("Travelers", "workday", "travelers.wd5.myworkdayjobs.com/External", "travelers.com", "St. Paul, MN", "fortune_500_enterprise", "insurance"),
    ("Principal Financial Group", "", "", "principal.com", "Des Moines, IA", "fortune_500_enterprise", "insurance"),
    ("Mutual of Omaha", "workday", "mutualofomaha.wd108.myworkdayjobs.com/External", "mutualofomaha.com", "Omaha, NE", "fortune_500_enterprise", "insurance"),
    ("Lowe's", "workday", "lowes.wd5.myworkdayjobs.com/LWS_External_CS", "lowes.com", "Mooresville, NC", "fortune_500_enterprise", "retail_consumer"),
    ("Procter & Gamble", "workday", "pg.wd5.myworkdayjobs.com/1000", "pg.com", "Cincinnati, OH", "fortune_500_enterprise", "retail_consumer"),
    ("Trimble", "workday", "trimble.wd1.myworkdayjobs.com/TrimbleCareers", "trimble.com", "Westminster, CO", "fortune_500_enterprise", "telecom_hardware"),
    ("Northrop Grumman", "workday", "ngc.wd1.myworkdayjobs.com/Northrop_Grumman_External_Site", "northropgrumman.com", "Falls Church, VA", "fortune_500_enterprise", "defense"),
    ("General Dynamics IT (GDIT)", "workday", "gdit.wd5.myworkdayjobs.com/External_Career_Site", "gdit.com", "Falls Church, VA", "fortune_500_enterprise", "defense"),
    ("L3Harris", "", "", "l3harris.com", "Melbourne, FL", "fortune_500_enterprise", "defense"),
    ("RTX", "workday", "globalhr.wd5.myworkdayjobs.com/REC_RTX_Ext_Gateway", "rtx.com", "Arlington, VA", "fortune_500_enterprise", "aerospace"),
    ("Lockheed Martin", "", "", "lockheedmartin.com", "Bethesda, MD", "fortune_500_enterprise", "defense"),
    ("Booz Allen Hamilton", "workday", "bah.wd1.myworkdayjobs.com/BAH_Jobs", "boozallen.com", "McLean, VA", "it_consulting", "defense"),
    ("Leidos", "workday", "leidos.wd5.myworkdayjobs.com/External", "leidos.com", "Reston, VA", "fortune_500_enterprise", "defense"),
    ("SAIC", "", "", "saic.com", "Reston, VA", "fortune_500_enterprise", "defense"),
    ("CACI", "workday", "caci.wd1.myworkdayjobs.com/External", "caci.com", "Reston, VA", "fortune_500_enterprise", "defense"),
    ("JPMorgan Chase", "oracle_hcm", "jpmc.fa.oraclecloud.com/CX_1001", "jpmorganchase.com", "Chicago, IL", "fortune_500_enterprise", "banking_fintech"),
    ("Tradeweb", "oracle_hcm", "ecnf.fa.us2.oraclecloud.com/CX", "tradeweb.com", "New York, NY", "midsize_b2b_saas", "banking_fintech"),
    ("Cboe Global Markets", "workday", "cboe.wd1.myworkdayjobs.com/External_Career_CBOE", "cboe.com", "Chicago, IL", "fortune_500_enterprise", "banking_fintech"),
    ("Health Care Service Corporation", "workday", "hcsc.wd1.myworkdayjobs.com/HCSC_External", "hcsc.com", "Chicago, IL", "fortune_500_enterprise", "insurance"),
    ("Crowe", "workday", "crowe.wd12.myworkdayjobs.com/External_Careers", "crowe.com", "Chicago, IL", "it_consulting", "it_consulting"),
    ("Illinois Tool Works", "workday", "itw.wd5.myworkdayjobs.com/External", "itw.com", "Glenview, IL", "fortune_500_enterprise", "manufacturing_industrial"),
    ("Sargent & Lundy", "workday", "sargentlundy.wd503.myworkdayjobs.com/SargentLundyCareers", "sargentlundy.com", "Chicago, IL", "other", "energy_utilities"),
    ("Elevance Health", "workday", "elevancehealth.wd1.myworkdayjobs.com/ANT", "elevancehealth.com", "Indianapolis, IN", "fortune_500_enterprise", "healthcare_biotech"),
    ("Northwestern Mutual", "workday", "northwesternmutual.wd5.myworkdayjobs.com/corporate-careers", "northwesternmutual.com", "Milwaukee, WI", "fortune_500_enterprise", "insurance"),
    ("Fiserv", "workday", "fiserv.wd5.myworkdayjobs.com/EXT", "fiserv.com", "Milwaukee, WI", "fortune_500_enterprise", "banking_fintech"),
    ("Rockwell Automation", "workday", "rockwellautomation.wd1.myworkdayjobs.com/External_Rockwell_Automation", "rockwellautomation.com", "Milwaukee, WI", "fortune_500_enterprise", "manufacturing_industrial"),
    ("Johnson Controls", "workday", "jci.wd5.myworkdayjobs.com/JCI", "johnsoncontrols.com", "Milwaukee, WI", "fortune_500_enterprise", "manufacturing_industrial"),
    ("Kraft Heinz", "workday", "heinz.wd1.myworkdayjobs.com/KraftHeinz_Careers", "kraftheinz.com", "Chicago, IL", "fortune_500_enterprise", "retail_consumer"),
    ("Hub International", "workday", "hubinternational.wd1.myworkdayjobs.com/HUBInternational", "hubinternational.com", "Chicago, IL", "other", "insurance"),
    ("Groupon", "greenhouse", "groupon", "groupon.com", "Chicago, IL", "midsize_b2b_saas", "retail_consumer"),
    ("Vivid Seats", "greenhouse", "vividseatsllc", "vividseats.com", "Chicago, IL", "midsize_b2b_saas", "retail_consumer"),
    ("SpotHero", "greenhouse", "spothero", "spothero.com", "Chicago, IL", "startup", "retail_consumer"),
    ("Kin Insurance", "ashby", "kin", "kin.com", "Chicago, IL", "startup", "insurance"),
    ("Built In", "greenhouse", "builtin", "builtin.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("Cision", "greenhouse", "cision", "cision.com", "Chicago, IL", "midsize_b2b_saas", "b2b_saas"),
    ("Epic Systems", "", "", "epic.com", "Verona, WI", "midsize_b2b_saas", "healthcare_biotech"),
    ("DRW", "greenhouse", "drweng", "drw.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Akuna Capital", "greenhouse", "akunacapital", "akunacapital.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("IMC Trading", "greenhouse", "imc", "imc.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Optiver", "greenhouse", "optiverus", "optiver.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Citadel", "", "", "citadel.com", "Miami, FL", "big_tech_ai_quant", "banking_fintech"),
    ("Jump Trading", "greenhouse", "jumptrading", "jumptrading.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Chicago Trading Company", "greenhouse", "chicagotradingcampus", "chicagotrading.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("PEAK6", "workday", "peak6group.wd1.myworkdayjobs.com/PEAK6", "peak6.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Belvedere Trading", "lever", "belvederetrading", "belvederetrading.com", "Chicago, IL", "big_tech_ai_quant", "banking_fintech"),
    ("Salesforce", "workday", "salesforce.wd12.myworkdayjobs.com/External_Career_Site", "salesforce.com", "Chicago, IL", "big_tech_ai_quant", "b2b_saas"),
    ("NVIDIA", "workday", "nvidia.wd5.myworkdayjobs.com/NVIDIAExternalCareerSite", "nvidia.com", "Santa Clara, CA", "big_tech_ai_quant", "ai_devtools"),
    ("Saint Luke's Health System (BJC)", "workday", "saintlukes.wd1.myworkdayjobs.com/saintlukeshealthcareers", "saintlukeskc.org", "Kansas City, MO", "other", "healthcare_biotech"),
];

/// The curated seed watchlist: St. Louis, Kansas City, Chicago and Midwest employers plus the
/// national defense, consulting, quant and big-tech employers that hire interns in those metros.
pub fn default_target_companies() -> Vec<TargetCompany> {
    SEED.iter()
        .map(
            |&(name, ats, board, website, city, company_type, industry)| TargetCompany {
                name: name.to_string(),
                ats: ats.to_string(),
                board: board.to_string(),
                website: website.to_string(),
                city: city.to_string(),
                company_type: company_type.to_string(),
                industry: industry.to_string(),
                enabled: true,
            },
        )
        .collect()
}

pub fn targets_path(data_dir: &Path) -> PathBuf {
    data_dir.join(TARGETS_FILE)
}

/// Read `targets.json`, or write the seed watchlist there when the file does not exist yet.
/// A file that exists but does not parse is an error: it is never overwritten.
pub fn load_or_seed_targets(data_dir: &Path) -> Result<Vec<TargetCompany>> {
    let path = targets_path(data_dir);
    match fs::read_to_string(&path) {
        Ok(body) => serde_json::from_str(&body)
            .with_context(|| format!("{} is not a valid target-company list", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let seed = default_target_companies();
            save_targets(data_dir, &seed)?;
            Ok(seed)
        }
        Err(e) => Err(e).with_context(|| format!("Failed to read {}", path.display())),
    }
}

/// Atomically replace `targets.json`.
pub fn save_targets(data_dir: &Path, targets: &[TargetCompany]) -> Result<()> {
    crate::storage::write_json_atomic(&targets_path(data_dir), &targets)
}

#[derive(Debug, Default)]
pub struct TargetsFetchOutput {
    pub postings: Vec<RawPosting>,
    pub results: Vec<SourceResult>,
    /// Enabled targets to route into Company Outreach: every outreach-only target (no supported
    /// ATS board) and every scanned target whose board answered with no internship postings. A
    /// board that failed outright is left out, since its openings are unknown, not zero.
    pub zero_posting_targets: Vec<TargetCompany>,
}

/// Postings an internship filter would accept, by title, degrees and source tag.
fn intern_posting_count(postings: &[RawPosting]) -> usize {
    postings
        .iter()
        .filter(|p| passes_level_and_degree(&p.title, &p.degrees, p.source_is_internship))
        .count()
}

/// Scan the boards of all enabled targets concurrently. One failing or rate-limited board never
/// affects another; each gets its own `ats:{name}` [`SourceResult`].
pub async fn fetch_target_companies(
    http: &HttpClient,
    targets: &[TargetCompany],
) -> TargetsFetchOutput {
    let mut out = TargetsFetchOutput::default();
    let mut seen = HashSet::new();
    let mut to_scan = Vec::new();
    for target in targets.iter().filter(|t| t.enabled) {
        if !seen.insert(target.name.trim().to_lowercase()) {
            continue; // A repeated name would collide on its `ats:{name}` source.
        }
        if !target.has_board() {
            out.zero_posting_targets.push(target.clone());
        } else if !target.has_supported_ats() {
            out.results.push(SourceResult::failed(
                target.source_name(),
                None,
                0,
                format!(
                    "unsupported ATS `{}` in targets.json; use one of {} or leave `ats` empty for an outreach-only target",
                    target.ats.trim(),
                    SUPPORTED_ATS.join(", ")
                ),
            ));
            out.zero_posting_targets.push(target.clone());
        } else {
            to_scan.push(target);
        }
    }

    let all = Semaphore::new(MAX_CONCURRENT_TARGETS);
    let workday = Semaphore::new(MAX_CONCURRENT_WORKDAY);
    let scans = to_scan.into_iter().map(|target| {
        let (all, workday) = (&all, &workday);
        async move {
            let _workday = match target.ats_key().as_str() {
                "workday" => workday.acquire().await.ok(),
                _ => None,
            };
            let _slot = all.acquire().await.ok();
            let (postings, result) =
                fetch_company_ats(http, &target.name, &target.ats, &target.board).await;
            (target, postings, result)
        }
    });
    for (target, postings, result) in join_all(scans).await {
        if result.status != SourceStatus::Failed && intern_posting_count(&postings) == 0 {
            out.zero_posting_targets.push(target.clone());
        }
        out.postings.extend(postings);
        out.results.push(result);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, ats: &str, board: &str) -> TargetCompany {
        TargetCompany {
            name: name.into(),
            ats: ats.into(),
            board: board.into(),
            website: format!("{}.test", name.to_lowercase()),
            city: "St. Louis, MO".into(),
            company_type: "startup".into(),
            industry: "b2b_saas".into(),
            enabled: true,
        }
    }

    fn http(dir: &Path) -> HttpClient {
        HttpClient::new(Default::default(), dir.into()).unwrap()
    }

    #[test]
    fn seed_catalog_is_well_formed() {
        let seed = default_target_companies();
        assert!((120..=170).contains(&seed.len()), "{}", seed.len());
        let mut names = HashSet::new();
        for t in &seed {
            assert!(names.insert(t.name.to_lowercase()), "duplicate {}", t.name);
            assert!(t.enabled, "{}", t.name);
            assert!(
                !t.website.is_empty() && !t.website.contains("://"),
                "{}",
                t.name
            );
            assert!(t.city.contains(", "), "{}: {}", t.name, t.city);
            assert!(
                COMPANY_TYPES.contains(&t.company_type.as_str()),
                "{}",
                t.name
            );
            assert!(INDUSTRIES.contains(&t.industry.as_str()), "{}", t.name);
            // Either a complete, supported board or fully outreach-only, never half of one.
            assert_eq!(t.ats.is_empty(), t.board.is_empty(), "{}", t.name);
            if t.has_board() {
                assert!(t.has_supported_ats(), "{}: {}", t.name, t.ats);
            }
        }
        let scanned = seed.iter().filter(|t| t.has_board()).count();
        assert!(scanned >= 100, "{scanned}");
        assert!(seed.len() - scanned >= 30);
        for metro in ["St. Louis, MO", "Kansas City, MO", "Chicago, IL"] {
            assert!(
                seed.iter().filter(|t| t.city == metro).count() >= 10,
                "{metro}"
            );
        }
        for ats in [
            "workday",
            "greenhouse",
            "lever",
            "ashby",
            "smartrecruiters",
            "rippling",
            "oracle_hcm",
        ] {
            assert!(seed.iter().any(|t| t.ats == ats), "{ats}");
        }
    }

    #[test]
    fn seeded_boards_parse_into_the_forms_each_ats_expects() {
        for t in default_target_companies().iter().filter(|t| t.has_board()) {
            match t.ats.as_str() {
                "workday" => assert!(t.board.contains(".myworkdayjobs.com/"), "{}", t.name),
                "oracle_hcm" => assert!(t.board.contains(".oraclecloud.com/"), "{}", t.name),
                _ => assert!(
                    !t.board.contains('/') && !t.board.contains(' '),
                    "{}: {}",
                    t.name,
                    t.board
                ),
            }
        }
    }

    #[test]
    fn seeds_then_reads_back_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(targets_path(dir.path()), dir.path().join("targets.json"));
        let seeded = load_or_seed_targets(dir.path()).unwrap();
        assert_eq!(seeded, default_target_companies());
        assert!(targets_path(dir.path()).exists());

        let mine = vec![target("Acme", "greenhouse", "acme"), {
            let mut t = target("Quiet Co", "", "");
            t.enabled = false;
            t
        }];
        save_targets(dir.path(), &mine).unwrap();
        assert_eq!(load_or_seed_targets(dir.path()).unwrap(), mine);
    }

    #[test]
    fn missing_fields_take_defaults_and_bad_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(targets_path(dir.path()), r#"[{"name":"Minimal"}]"#).unwrap();
        let t = &load_or_seed_targets(dir.path()).unwrap()[0];
        assert!(t.enabled && !t.has_board());
        assert_eq!(
            (t.company_type.as_str(), t.industry.as_str()),
            ("other", "other")
        );

        fs::write(targets_path(dir.path()), "{not json").unwrap();
        assert!(load_or_seed_targets(dir.path()).is_err());
        // The user's broken file is left for them to fix.
        assert_eq!(
            fs::read_to_string(targets_path(dir.path())).unwrap(),
            "{not json"
        );
    }

    #[test]
    fn intern_counting_uses_the_posting_filter() {
        let posting = |title: &str| RawPosting {
            title: title.into(),
            ..Default::default()
        };
        assert_eq!(
            intern_posting_count(&[
                posting("Software Engineer Intern"),
                posting("Senior Software Engineer"),
                posting("Summer 2027 Co-op, Data"),
            ]),
            2
        );
        assert_eq!(intern_posting_count(&[posting("Staff Engineer")]), 0);
    }

    #[tokio::test]
    async fn outreach_only_disabled_duplicate_and_unsupported_targets_need_no_network() {
        let dir = tempfile::tempdir().unwrap();
        let mut disabled = target("Off", "", "");
        disabled.enabled = false;
        let targets = vec![
            target("Outreach Only", "", ""),
            target("Half Configured", "greenhouse", " "),
            target("Typo", "taleo", "typo"),
            target("outreach only", "greenhouse", "dup"),
            disabled,
        ];
        let out = fetch_target_companies(&http(dir.path()), &targets).await;
        assert!(out.postings.is_empty());
        let zero: Vec<&str> = out
            .zero_posting_targets
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(zero, vec!["Outreach Only", "Half Configured", "Typo"]);
        // Only the unsupported ATS is reported, as a config error naming the target.
        assert_eq!(out.results.len(), 1);
        assert_eq!(out.results[0].source_name, "ats:Typo");
        assert_eq!(out.results[0].status, SourceStatus::Failed);
        assert!(out.results[0]
            .error
            .as_deref()
            .unwrap()
            .contains("unsupported ATS `taleo`"));
    }

    /// Live check that every seeded board still answers. Run before refreshing the seed list:
    /// `cargo test --lib live_seed_boards -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "hits every seeded employer's live ATS"]
    async fn live_seed_boards() {
        let dir = tempfile::tempdir().unwrap();
        let out = fetch_target_companies(&http(dir.path()), &default_target_companies()).await;
        let failed: Vec<String> = out
            .results
            .iter()
            .filter(|r| r.status == SourceStatus::Failed)
            .map(|r| format!("{}: {}", r.source_name, r.error.clone().unwrap_or_default()))
            .collect();
        for r in out
            .results
            .iter()
            .filter(|r| r.status == SourceStatus::Partial)
        {
            eprintln!("partial {}: {:?}", r.source_name, r.warnings);
        }
        eprintln!(
            "{} boards, {} postings, {} zero-internship or outreach-only targets",
            out.results.len(),
            out.postings.len(),
            out.zero_posting_targets.len()
        );
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
