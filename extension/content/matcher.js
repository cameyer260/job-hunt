// Qualifier-safe semantic field matcher, Answer Memory lookup, EEO Hispanic/White
// resolver, and multi-resume job-title suggester.
(() => {
  const JH = (window.JH = window.JH || {});

  const OTHER_PERSON =
    /\b(emergency|reference|referee|referred|referral|referrer|recruiter|recommender|guarantor|guardian|spouse|beneficiary|relative|supervisor|manager|next of kin|parent)\b/;

  // Text-only profile keys must NEVER match radio/checkbox/yesno choice widgets (e.g. "Preferred contact: Phone").
  const TEXT_ONLY_KEYS = new Set([
    'personal.first_name',
    'personal.last_name',
    'personal.preferred_name',
    'personal.full_name',
    'personal.email',
    'personal.phone',
    'personal.linkedin',
    'personal.github',
    'personal.portfolio',
    'personal.x_url',
    'personal.address_line1',
    'personal.address_line2',
    'personal.city',
    'personal.county',
    'personal.postal_code',
    'personal.location_full',
    'defaults.earliest_start_date',
    'defaults.desired_salary',
    'profile.skills_csv',
  ]);

  const SHORT_LABEL = (i) => (i.rawLabel || '').length <= 75;

  // Ordered high-confidence semantic rules (returns null when ambiguous so we never fill wrong data).
  const SEMANTIC_RULES = [
    ['personal.first_name', (i) => SHORT_LABEL(i) && (i.ac === 'given-name' || /\b(first|given)[\s_-]?name\b|\bforename\b|\blegal first name\b/.test(i.hay)) && !OTHER_PERSON.test(i.hay) && !/\bmiddle\b/.test(i.hay)],
    ['personal.last_name', (i) => SHORT_LABEL(i) && (i.ac === 'family-name' || /\b(last|family)[\s_-]?name\b|\bsurname\b|\blegal last name\b/.test(i.hay)) && !OTHER_PERSON.test(i.hay)],
    ['personal.preferred_name', (i) => SHORT_LABEL(i) && /\bpreferred[\s_-]?(first[\s_-]?)?name\b|\bnickname\b/.test(i.hay) && !OTHER_PERSON.test(i.hay)],
    ['personal.full_name', (i) => SHORT_LABEL(i) && (i.ac === 'name' || /\bfull[\s_-]?name\b|\blegal name\b/.test(i.hay) || i.label === 'name' || i.name === 'name' || /_systemfield_name/.test(i.name)) && !OTHER_PERSON.test(i.hay) && !/\b(company|school|university|first|last|middle|preferred|user|prior|other|previous|former|maiden|used)\b/.test(i.hay)],
    ['personal.email', (i) => SHORT_LABEL(i) && (i.ac === 'email' || i.type === 'email' || /\be[\s_-]?mail\b/.test(i.hay)) && !OTHER_PERSON.test(i.hay) && !/\b(confirm|verify)\b/.test(i.hay)],
    ['personal.phone_device_type', (i) => SHORT_LABEL(i) && /\bphone\b.*\b(device|type)\b|\bdevice[\s_-]?type\b/.test(i.hay)],
    ['personal.phone', (i) => SHORT_LABEL(i) && (i.ac === 'tel' || i.type === 'tel' || (/\b(phone|mobile|telephone|cell)\b/.test(i.hay) && !/\b(extension|ext|device|type|code|country|sms|text)\b/.test(i.hay))) && !OTHER_PERSON.test(i.hay) && !/\b(secondary|alternate|fax)\b/.test(i.hay)],
    ['personal.linkedin', (i) => SHORT_LABEL(i) && /linkedin/.test(i.hay)],
    ['personal.github', (i) => SHORT_LABEL(i) && /github/.test(i.hay)],
    ['personal.x_url', (i) => SHORT_LABEL(i) && /\btwitter\b|\bx\.com\b|\bx\s+(url|profile|handle)\b/.test(i.hay)],
    ['personal.portfolio', (i) => SHORT_LABEL(i) && (/\bportfolio\b|\bpersonal\s*(web)?sites?\b|\bwebsites?\b|\bblog\b/.test(i.hay) || /^additional\s+link$/.test(i.label)) && !/\b(company|employer|linkedin|github|twitter)\b/.test(i.hay)],
    ['personal.address_line1', (i) => SHORT_LABEL(i) && (i.ac === 'street-address' || i.ac === 'address-line1' || /\b(street\s*address|address\s*line\s*1|addressline1|mailing\s*address)\b/.test(i.hay) || i.label === 'address')],
    ['personal.address_line2', (i) => SHORT_LABEL(i) && (i.ac === 'address-line2' || /\b(address\s*line\s*2|addressline2|apt|suite|unit)\b/.test(i.hay))],
    ['personal.city', (i) => SHORT_LABEL(i) && (i.ac === 'address-level2' || (/\bcity\b/.test(i.hay) && !/\b(university|school|company)\b/.test(i.hay)))],
    ['personal.county', (i) => SHORT_LABEL(i) && /\bcounty\b/.test(i.hay)],
    ['personal.state', (i) => SHORT_LABEL(i) && (i.ac === 'address-level1' || /\b(state|province|region|countryregion)\b/.test(i.hay)) && !/\b(united states|please state|state whether|state your|export|itar|ear|compliance)\b/.test(i.hay) && !(/\bcountry\s*[\/_-]\s*region\b/.test(i.hay) || (/\bcountry\b/.test(i.label) && !/\b(state|province)\b/.test(i.label)))],
    ['personal.postal_code', (i) => SHORT_LABEL(i) && (i.ac === 'postal-code' || /\b(postal|zip)[\s_-]?code\b|\bzip\b|\bpostcode\b/.test(i.hay))],
    ['personal.country', (i) => SHORT_LABEL(i) && (i.ac === 'country' || i.ac === 'country-name' || /\bcountry\s*[\/_-]\s*region\b/.test(i.hay) || (/\bcountry\b/.test(i.hay) && !/\b(code|phone|calling|dial|region|state|citizenship|residency|sanction|export|authoriz\w*|eligib\w*|work|sponsor\w*|based)\b/.test(i.hay))) && !/\b(code|phone|calling|dial|citizenship|residency|sanction|export|authoriz\w*|eligib\w*|work|sponsor\w*|based)\b/.test(i.hay)],
    ['personal.location_full', (i) => SHORT_LABEL(i) && !i.inRepeatingSection && !/workexperience|education/i.test(`${i.id} ${i.name}`) && (/\b(current\s*location|your\s*location|where\s+are\s+you\s+(?:currently\s+)?located|location \(city\))\b/.test(i.hay) || i.label === 'location')],

    // Work authorization & sponsorship (match sponsorship/immigration support BEFORE general work_auth
    // so phrasings like "Will you require Immigration Support to maintain work authorization" map to requires_sponsorship)
    [
      'work_auth.requires_sponsorship',
      (i) =>
        !/\bwithout\b.{0,35}\b(sponsor\w*|visa|immigration\s+(support|assistance|sponsorship|petition)|work\s+permit)\b/.test(
          i.hay
        ) &&
        /\bsponsor\w*\b|\bimmigration\s+(support|assistance|sponsorship|petition)\b|\b(require|need)\w*.{0,35}\b(visa|work\s+permit|immigration|employer\s+support|company\s+support)\b|\b(require|need)\w*.{0,35}\b(support|assistance)\b.{0,35}\bwork\s+authoriz\w*\b|\bvisa\s+(status|support|assistance)\b/.test(
          i.hay
        ),
    ],
    [
      'work_auth.citizenship_status',
      (i) =>
        !/^\s*(are|do|will|have)\s+you\b/.test(i.label) &&
        /\b(employment|work)\s+eligibilit\w*\b|\bwork\s+authoriz\w*\s+(status|type|category|option)\b|\b(citizenship|immigration)\s+status\b/.test(
          i.hay
        ) &&
        !/\b(export|sanction|embargo|cuba|iran|north korea|syria|russia|crimea)\b/.test(i.hay),
    ],
    [
      'work_auth.us_authorized',
      (i) =>
        /\b(authoriz\w*|eligib\w*|legally|right)\b.{0,45}\bwork\b|\bwork\b.{0,45}\b(authoriz\w*|eligib\w*|permit)\b/.test(
          i.hay
        ) &&
        (!/\b(sponsor\w*|immigration\s+(support|assistance|sponsorship|petition))\b/.test(i.hay) ||
          /\bwithout\b.{0,35}\b(sponsor\w*|visa|immigration\s+(support|assistance|sponsorship|petition)|work\s+permit)\b/.test(
            i.hay
          )),
    ],
    [
      'work_auth.us_citizen',
      (i) =>
        (/\bu\.?s\.?\s*citizen\b|\bcitizen\s+of\s+the\s+united\s+states\b|\b8\s*u\.?s\.?c\.?\s*1324b\b/.test(i.hay) ||
          (/\bprotected\s+individual\b/.test(i.hay) && /\bu\.?s\.?\s*export\s+control|\bitar\b|\bear\b/.test(i.hay))) &&
        !/\b(sanction|embargo|cuba|iran|north korea|syria|russia|crimea|belarus|most recent country|citizenship\s+status)\b/.test(
          i.hay
        ),
    ],
    ['work_auth.over_18', (i) => /\b(over|at least|older than)\s+(the\s+age\s+of\s+)?18\b|\b18\s*(years|or older|\+)\b|\bage\s+of\s+18\b|\blegal working age\b/.test(i.hay)],

    // Education (check enrollment/currently_attending BEFORE school & degree so yes/no questions like
    // "Are you currently enrolled at a university?" or "Are you currently enrolled in a degree program?" map cleanly)
    [
      'education.currently_attending',
      (i) =>
        (/\bcurrently\s+(enrolled|attending|pursuing)\b|\breturning\s+to\s+(?:an?\s+)?(school|university|college|undergraduate|graduate|degree|academic)\b/.test(
          i.hay
        ) &&
          !/\b(gpa|grade\s*point|grad(uation)?\s+year)\b|\b(which|what|when|provide|enter|include)\b.{0,40}\b(school|university|college|degree|major|gpa|date|year|month)\b/.test(
            i.hay
          )),
    ],
    [
      'education.school',
      (i) =>
        ((SHORT_LABEL(i) && /\b(school|university|college|institution)\b/.test(i.hay)) ||
          ((i.rawLabel || '').length <= 185 &&
            /\bwhich\s+(school|university|college|institution)\b.{0,45}\b(attending|attend|graduated)\b/.test(i.hay))) &&
        !/\b(year|date|grad\w*|gpa|degree|major|project|impressive|describe|plan\s+to|alum\w*|program|track|high\s+school|site)\b/.test(
          i.hay
        ),
    ],
    [
      'education.completed_degree',
      (i) =>
        /\b(already\s+completed|have\s+you\s+(already\s+)?(completed|earned|obtained|received)|completed\s+degrees?|degrees?\s+(have\s+you\s+)?(already\s+)?(completed|earned))\b/.test(
          i.hay
        ) && /\bdegrees?\b/.test(i.hay),
    ],
    ['education.degree', (i) => SHORT_LABEL(i) && /\bdegree\b/.test(i.hay) && !/^\s*when\b|\b(year|date|month|already\s+completed|complete\s+your\s+degree|finish\s+your\s+degree)\b/.test(i.hay)],
    ['education.field_of_study', (i) => SHORT_LABEL(i) && /\b(field\s+of\s+study|major|discipline|area\s+of\s+study)\b/.test(i.hay)],
    ['education.meets_min_gpa', (i) => /\b(minimum|at\s+least|above|greater\s+than|>=?|meet\w*)\b.{0,30}\b\d\.\d{1,2}\b.{0,35}\bgpa\b|\bgpa\b.{0,30}\b(minimum|at\s+least|above|greater\s+than|>=?)\b.{0,20}\b\d\.\d{1,2}\b/.test(i.hay)],
    [
      'education.gpa',
      (i) =>
        ((SHORT_LABEL(i) && /\bgpa\b|\bgrade\s*point\b|\bgradeaverage\b|\boverall\s+result\b/.test(i.hay)) ||
          ((i.rawLabel || '').length <= 200 &&
            /\b(what\s+is\s+your|provide\s+your|enter\s+your|current\s+or\s+final|cumulative|overall)\b.{0,35}\bgpa\b|\bgpa\b.{0,25}\b(scale|4\.0)\b/.test(
              i.hay
            ))) &&
        !/\b(comments?|notes?|explain|describe|elaborate)\b/.test(i.hay),
    ],
    [
      'education.grad_date',
      (i) =>
        (i.rawLabel || '').length <= 120 &&
        ((/\b(expected\s+)?grad(uation)?\s+date\b/.test(i.hay) && /\bmonth\b/.test(i.hay)) ||
          /\bwhen\s+do\s+you\s+(?:expect\s+to\s+)?(?:graduat\w*|complete\s+your\s+degree|finish\s+your\s+degree)\b/.test(i.hay)) &&
        !/\bhigh\s+school\b/.test(i.hay),
    ],
    [
      'education.grad_year',
      (i) =>
        ((SHORT_LABEL(i) &&
          (/\b(expected|intended|anticipated|estimated)?\s*grad(uation)?\s*(year|date)\b|\bwhat\s+year\s+(will|do)\s+you\s+graduat|\bend\s+date\s+year\b/.test(
            i.hay
          ))) ||
          ((i.rawLabel || '').length <= 200 &&
            /\b(expected|intended|anticipated|estimated)\s+grad(uation)?\s+year\b|\bgrad(uation)?\s+year\b.{0,40}\b(degree|program|pursuing)\b/.test(
              i.hay
            ))) &&
        !/\b(month|high\s+school)\b/.test(i.hay),
    ],
    ['education.grad_month', (i) => SHORT_LABEL(i) && (/\bgrad(uation)?\s*month\b|\bend\s+date\s+month\b/.test(i.hay))],
    ['education.start_year', (i) => SHORT_LABEL(i) && /\bstart\s+date\s+year\b/.test(i.hay)],
    ['education.start_month', (i) => SHORT_LABEL(i) && /\bstart\s+date\s+month\b/.test(i.hay)],
    ['experience.has_prior_internship', (i) => /\b(prior|previous|past)\b.{0,25}\b(intern(ship)?|co-?op)\b|\bcompleted\s+(an?|any)\s+(prior\s+|previous\s+)?(intern(ship)?|co-?op)\b/.test(i.hay) && !/\b(at|with)\s+[a-z]+\s*\??$/.test(i.hay)],

    // EEO / Voluntary disclosures
    [
      'eeo.hispanic_or_latino',
      (i) =>
        /\bhispanicorlatino\b/.test(i.hay) ||
        (!/ethnicitymulti|\bnot\s+hispanic\s+or\s+latino\b/.test(i.hay) &&
          /\bhispanic\b|\blatin[oxae]\b/.test(i.hay) &&
          !/\brace\b/.test(i.hay.replace(/regardless\s+of\s+race/g, ''))),
    ],
    ['eeo.race', (i) => /\b(race|racial|ethnic\w*)\b/.test(i.hay)],
    ['eeo.gender', (i) => /\bgender\b|\bsex\b/.test(i.hay) && !/\bsexual\s+orientation\b|\btransgender\b/.test(i.hay)],
    ['eeo.lgbtq_member', (i) => /\b(member\s+of|part\s+of|consider\s+yourself|identify\s+as)\b.{0,95}\blgbtq/i.test(i.hay)],
    ['eeo.sexual_orientation', (i) => /\bsexual\s+orientation\b|\blgbtq/.test(i.hay)],
    ['eeo.transgender', (i) => /\btransgender\b/.test(i.hay)],
    [
      'eeo.veteran_status',
      (i) =>
        !/\b(government\s+entity|allied\s+forces|support\s+of\s+the\s+u\.?s\.?\s+military)\b/.test(i.hay) &&
        (/\bveteran\b/.test(i.hay) || /\bmilitary\s+(service|status|branch|experience|background)\b/.test(i.hay)),
    ],
    ['eeo.disability_status', (i) => /\bdisabilit\w*\b/.test(i.hay)],

    // Common screening defaults
    ['defaults.how_did_you_hear', (i) => /(how|where)\s+did\s+you\s+(?:\w+\s+){0,2}(hear|learn|find)|(how|where).{0,30}\b(hear|find)\b.{0,20}\b(us|role|position|job|about)\b|referral\s*source|sourcesection/.test(i.hay)],
    [
      'defaults.willing_to_relocate',
      (i) =>
        (/\brelocat\w*\b|willing to (move|relocate)/.test(i.hay) &&
          !/\bwhich\b.{0,35}\b(office|location|cit(y|ies)|site|campus|hub)|\bselect\s+all\s+that\s+apply\b/.test(i.hay)),
    ],
    ['defaults.contractual_restrictions', (i) => /\b(contractual\s+restrictions?|non[\s-]?compete|non[\s-]?solicit\w*|restrictive\s+covenant|employment\s+restrictions?|intellectual\s+property\s+restrictions?|confidentiality\s+obligations?|conflict\s+of\s+interest)\b/.test(i.hay)],
    ['defaults.used_prior_names', (i) => !/\b(please\s+list|specify|enter|provide)\b/.test(i.hay) && /\b(prior|other|different|former|maiden)\s+(legal\s+)?names?\b.{0,35}\b(used|known|legal)|\bused\s+any\s+(prior|other)\s+names?\b|\bunder\s+(another|a\s+different|any\s+other)\s+name\b/.test(i.hay)],
    ['defaults.can_perform_essential_functions', (i) => /\b(able|capable)\s+to\s+perform\b.{0,45}\bessential\s+(job\s+)?functions\b|\bcan\s+you\s+perform\b.{0,35}\bessential\s+(job\s+)?functions\b|\bessential\s+(job\s+)?functions\b.{0,95}\baccommodation\b/.test(i.hay)],
    ['defaults.desired_salary', (i) => SHORT_LABEL(i) && /\b(desired|expected)\s+(salary|compensation|pay)\b|\b(salary|compensation|pay)\s+expectations?\b/.test(i.hay)],
    ['defaults.previously_worked_here', (i) => !/\b(related\s+to|family\s+member|relatives?|spouse|referr|under\s+(another|a\s+different|any\s+other)\s+name|government\s+entity)\b/.test(i.hay) && /\bpreviously\b.{0,50}\b(work\w*|employ\w*)|\bformer\w*\b.{0,25}\b(employ\w*|worker)|\bever\b.{0,50}\b(work\w*|employ\w*)\b.{0,55}\b(here|us|company|for|by|at|with|affiliate|subsidiar|division)|previousworker/.test(i.hay)],
    ['defaults.related_to_employee', (i) => !/\bgovernment\s+entity\b/.test(i.hay) && (/related to\b.{0,35}\b(employee|someone|anyone)|\b(family\s+member|relatives?)\b.{0,40}\b(work\w*|employ\w*)/.test(i.hay))],
    ['defaults.consent_sms', (i) => /\b(sms|text\s*message)\b.{0,35}\b(consent|opt|recruit|receive)\b/.test(i.hay)],
    ['defaults.target_season', (i) => SHORT_LABEL(i) && /\b(intern(ship)?\s+season|preferred\s+season|which\s+season|target\s+season|term\s+are\s+you\s+interested)\b/.test(i.hay)],
    ['defaults.earliest_start_date', (i) => SHORT_LABEL(i) && /\b(ideal|earliest|available|preferred|desired|expected|anticipated|target|possible)\s+start\s+date\b|\bdate\s+of\s+availability\b|\bavailability\s+date\b|\bwhen\s+(can|are)\s+you\s+(able\s+to\s+)?(start|join|available)\b/.test(i.hay)],
    ['profile.skills_csv', (i) => SHORT_LABEL(i) && /\b(technical\s+)?skills\b/.test(i.hay) && !/\b(years|experience|level|rate|proficiency)\b/.test(i.hay)],
  ];

  function buildFieldInfo(el, explicitLabel = '') {
    const label = (explicitLabel || JH.getFieldLabel(el) || '').trim();
    const ac = (el?.getAttribute?.('autocomplete') || '').toLowerCase();
    const name = (el?.getAttribute?.('name') || '').toLowerCase();
    const id = (el?.id || '').toLowerCase();
    const daid = (el?.getAttribute?.('data-automation-id') || '').toLowerCase();
    const aria = (el?.getAttribute?.('aria-label') || '').toLowerCase();
    const placeholder = (el?.placeholder || '').toLowerCase();
    const type = (el?.type || '').toLowerCase();
    const hay = `${label} ${name} ${id} ${daid} ${aria} ${ac} ${placeholder}`.toLowerCase();
    const inRepeatingSection = Boolean(
      el?.closest?.(
        '[data-automation-id*="workExperience" i], [data-automation-id*="education" i], [id*="WorkExperience" i], [id*="Education" i], [class*="work-experience" i], [class*="workExperience" i]'
      )
    );
    return {
      label: label.toLowerCase(),
      rawLabel: label,
      ac,
      name,
      id,
      daid,
      aria,
      placeholder,
      type,
      hay,
      inRepeatingSection,
    };
  }

  function mapSemanticKey(info) {
    for (const [key, pred] of SEMANTIC_RULES) {
      try {
        if (pred(info)) return key;
      } catch {
        /* ignore */
      }
    }
    return null;
  }

  function resolveSemanticValue(semanticKey, profile, jobContext = null, fieldInfo = null) {
    if (!semanticKey || !profile) return null;
    const P = profile.personal || {};
    const W = profile.work_authorization || {};
    const E = (profile.education && profile.education[0]) || {};
    const EEO = profile.eeo || {};
    const D = profile.defaults || {};

    switch (semanticKey) {
      case 'personal.first_name': return P.first_name || (P.full_name || '').split(/\s+/)[0] || null;
      case 'personal.last_name': return P.last_name || (P.full_name || '').split(/\s+/).slice(1).join(' ') || null;
      case 'personal.preferred_name': return P.preferred_name || P.first_name || null;
      case 'personal.full_name': return P.full_name || [P.first_name, P.last_name].filter(Boolean).join(' ') || null;
      case 'personal.email': return P.email || null;
      case 'personal.phone': return P.phone || null;
      case 'personal.phone_device_type': return P.phone_device_type || 'Mobile';
      case 'personal.linkedin': return P.linkedin || null;
      case 'personal.github': return P.github || null;
      case 'personal.portfolio': return P.portfolio || null;
      case 'personal.x_url': return P.x_url || null;
      case 'personal.address_line1': return P.address_line1 || null;
      case 'personal.address_line2': return P.address_line2 || null;
      case 'personal.city': return P.city || null;
      case 'personal.county': return P.county || null;
      case 'personal.state': return P.state || P.state_abbr || null;
      case 'personal.postal_code': return P.postal_code || null;
      case 'personal.country': return P.country || 'United States';
      case 'personal.location_full':
        return [P.city, P.state_abbr || P.state, P.country].filter(Boolean).join(', ') || null;

      case 'work_auth.us_authorized': return W.us_authorized ? 'Yes' : 'No';
      case 'work_auth.requires_sponsorship': return W.requires_sponsorship ? 'Yes' : 'No';
      case 'work_auth.citizenship_status': return W.citizenship_status || (W.us_citizen ? 'US Citizen' : null);
      case 'work_auth.us_citizen': return W.us_citizen ? 'Yes' : 'No';
      case 'work_auth.over_18': return W.over_18 ? 'Yes' : 'No';

      case 'education.school': return E.school || null;
      case 'education.completed_degree': {
        const edus = Array.isArray(profile.education) ? profile.education : [];
        if (!edus.length) return null;
        const nowYear = new Date().getFullYear();
        const completed = edus.find(
          (e) => e && e.currently_attending === false && (!e.end_year || Number(e.end_year) <= nowYear)
        );
        if (completed) return completed.degree || completed.degree_level || null;
        return 'I have not yet completed a degree';
      }
      case 'education.degree': return E.degree || E.degree_level || null;
      case 'education.field_of_study': return E.field_of_study || null;
      case 'education.meets_min_gpa': {
        const userGpa = parseFloat(E.gpa);
        if (!Number.isFinite(userGpa)) return null;
        const m = String(fieldInfo?.rawLabel || fieldInfo?.hay || '').match(/\b([0-4]\.\d{1,2})\b/);
        const reqGpa = m ? parseFloat(m[1]) : 3.0;
        return userGpa >= reqGpa ? 'Yes' : 'No';
      }
      case 'education.gpa': return E.gpa || null;
      case 'education.grad_date': {
        if (!E.end_year) return null;
        if (/mm\s*\/\s*yyyy/i.test(fieldInfo?.hay || '')) {
          return `${String(E.end_month || 12).padStart(2, '0')}/${E.end_year}`;
        }
        return E.end_month ? `${JH.MONTHS[E.end_month]} ${E.end_year}` : String(E.end_year);
      }
      case 'education.grad_year': return E.end_year ? String(E.end_year) : null;
      case 'education.grad_month': return E.end_month ? JH.MONTHS[E.end_month] : null;
      case 'education.start_year': return E.start_year ? String(E.start_year) : null;
      case 'education.start_month': return E.start_month ? JH.MONTHS[E.start_month] : null;
      case 'education.currently_attending':
        return typeof E.currently_attending === 'boolean'
          ? (E.currently_attending ? 'Yes' : 'No')
          : null;
      case 'experience.has_prior_internship': {
        const exps = Array.isArray(profile.experience) ? profile.experience : [];
        if (!exps.length) return null;
        return exps.some((e) => /\b(intern|co-?op)\b/i.test(e.title || '')) ? 'Yes' : 'No';
      }

      case 'eeo.hispanic_or_latino': return EEO.hispanic_or_latino || null;
      case 'eeo.race': return EEO.race || null;
      case 'eeo.gender': return EEO.gender || null;
      case 'eeo.lgbtq_member': {
        const ori = String(EEO.sexual_orientation || '').toLowerCase();
        const trans = String(EEO.transgender || '').toLowerCase();
        if (!ori && !trans) return null;
        if (/hetero|straight/.test(ori) && (!trans || trans === 'no')) return 'No';
        if (ori && !/decline|prefer not/.test(ori)) return 'Yes';
        return null;
      }
      case 'eeo.sexual_orientation': return EEO.sexual_orientation || null;
      case 'eeo.transgender': return EEO.transgender || null;
      case 'eeo.veteran_status': return EEO.veteran_status || null;
      case 'eeo.disability_status': return EEO.disability_status || null;

      case 'defaults.how_did_you_hear': return D.how_did_you_hear || null;
      case 'defaults.willing_to_relocate': return D.willing_to_relocate || null;
      case 'defaults.previously_worked_here': return D.previously_worked_here || null;
      case 'defaults.related_to_employee': return D.related_to_employee || null;
      case 'defaults.contractual_restrictions': return D.contractual_restrictions || 'No';
      case 'defaults.used_prior_names': return D.used_prior_names || 'No';
      case 'defaults.can_perform_essential_functions': return D.can_perform_essential_functions || 'Yes';
      case 'defaults.desired_salary': {
        const jd = String(jobContext?.jobDescription || '');
        const rangeMatch = jd.match(
          /\$[\d,]+(?:\.\d{2})?(?:\s*[kK])?(?:\s*(?:\/|\s*per\s*)(?:hr|hour|yr|year|month|wk|week))?\s*(?:-|–|—|to)\s*\$[\d,]+(?:\.\d{2})?(?:\s*[kK])?(?:\s*(?:\/|\s*per\s*)(?:hr|hour|yr|year|month|wk|week))?/
        );
        if (rangeMatch) return rangeMatch[0].replace(/\s+/g, ' ').trim();
        return D.desired_salary || '$90,000';
      }
      case 'defaults.consent_sms': return D.consent_sms || null;
      case 'defaults.target_season': return D.target_season || null;
      case 'defaults.earliest_start_date': {
        const raw = D.earliest_start_date || null;
        if (!raw) return null;
        const dm = String(raw).match(/^(\d{4})-(\d{2})(?:-(\d{2}))?$/);
        if (dm) {
          const h = fieldInfo?.hay || '';
          if (/\b(mm\s*\/\s*yyyy|month\s*\/\s*year)\b/i.test(h)) {
            return `${dm[2]}/${dm[1]}`;
          }
          if (/\bmonth\s+and\s+year\b|\bmonth\s+year\b/i.test(h)) {
            return `${JH.MONTHS[Number(dm[2])] || dm[2]} ${dm[1]}`;
          }
        }
        return raw;
      }
      case 'profile.skills_csv': {
        const picked = selectTailoredSkills(profile, jobContext, 10);
        return picked.selected.length ? picked.selected.join(', ') : null;
      }
      default: return null;
    }
  }

  // Build ordered list of candidate values for dropdowns (handles e.g. Race: Hispanic -> fallback White, State: Illinois -> IL)
  function resolveCandidateValues(semanticKey, primaryValue, profile) {
    const out = [];
    const push = (v) => {
      if (v && !out.includes(v)) out.push(String(v));
    };
    push(primaryValue);
    if (!profile) return out;
    if (semanticKey === 'eeo.race') {
      push(profile.eeo?.race);
      if (/hispanic|latin/i.test(String(profile.eeo?.race || ''))) {
        push('Hispanic, Latinx or of Spanish Origin');
        push('Hispanic');
        push('Latino');
        push('Latinx');
      }
      push(profile.eeo?.race_fallback);
    } else if (semanticKey === 'personal.state') {
      push(profile.personal?.state);
      push(profile.personal?.state_abbr);
    } else if (semanticKey === 'personal.country') {
      push('United States of America');
      push('United States');
      push('USA');
    } else if (semanticKey === 'education.school') {
      push(profile.education?.[0]?.school);
      push('Other (School Not Listed)');
      push('Other (Not Listed)');
      push('Other');
    } else if (semanticKey === 'education.grad_date') {
      const e = profile.education?.[0];
      if (e?.end_year) {
        const m = Number(e.end_month || 0);
        if (m >= 1 && m <= 12) {
          push(`${JH.MONTHS[m]} ${e.end_year}`);
          const season = m >= 8 ? 'Fall' : m <= 5 ? 'Spring' : 'Summer';
          push(`${season} ${e.end_year}`);
          push(`${String(m).padStart(2, '0')}/${e.end_year}`);
        }
        push(String(e.end_year));
      }
    } else if (semanticKey === 'work_auth.us_citizen') {
      if (profile.work_authorization?.us_citizen) {
        push('Yes');
        push('U.S. Citizen');
        push('US Citizen');
        push('A United States Citizen');
      }
    } else if (semanticKey === 'eeo.lgbtq_member') {
      push(primaryValue);
      if (String(primaryValue || '').toLowerCase() === 'no') {
        push('No');
        push('Heterosexual');
        push('Straight');
      }
    } else if (semanticKey === 'education.completed_degree') {
      if (/not\s+yet\s+completed/i.test(String(primaryValue || ''))) {
        push('I have not yet completed a degree');
        push('Have not completed a degree');
        push('None');
        push('No degree');
        push('High School');
      } else {
        push(primaryValue);
      }
    } else if (semanticKey === 'education.degree') {
      const e = profile.education?.[0];
      push(e?.degree);
      push(e?.degree_level);
      push("Bachelor's Degree");
      push('Bachelor of Science');
      push('BS');
    } else if (semanticKey === 'eeo.gender') {
      const v = String(primaryValue || '').toLowerCase();
      if (v === 'male' || v === 'man') {
        push('Male');
        push('Man');
      } else if (v === 'female' || v === 'woman') {
        push('Female');
        push('Woman');
      }
    } else if (semanticKey === 'eeo.sexual_orientation') {
      const v = String(primaryValue || '').toLowerCase();
      if (/hetero|straight/.test(v)) {
        push('Heterosexual');
        push('Straight');
        push('Heterosexual / Straight');
      }
    } else if (semanticKey === 'eeo.veteran_status') {
      const v = String(primaryValue || '');
      const isNonVeteran =
        /\b(not\s+a\s+(?:protected\s+)?veteran|non[\s-]?veteran|^no$)\b/i.test(v) &&
        !/\b(identify\s+as\s+(?:a\s+|one\s+or\s+more\b.*\b)?veterans?|i\s+am\s+a\s+(?:protected\s+|disabled\s+|military\s+)?veteran)\b/i.test(
          v
        );
      if (isNonVeteran) {
        // Prefer "I am not a veteran" before "I am not a protected veteran" so 4-option VEVRAA
        // dropdowns pick the non-veteran choice rather than "I identify as a veteran, just not a protected veteran".
        return ['I am not a veteran', 'Not a veteran', 'I am not a protected veteran', 'No'];
      }
      push('I am not a veteran');
      push('I am not a protected veteran');
      push('Not a veteran');
      push('No');
    } else if (semanticKey === 'eeo.disability_status') {
      push('No, I do not have a disability');
      push('No, I do not have a disability and have not had one in the past');
      push('No');
    } else if (semanticKey === 'defaults.how_did_you_hear') {
      push('LinkedIn');
      push('Job Board');
      push('Online Job Board');
      push('Website');
      push('Company Website');
      push('Career Site');
      push('Careers Page');
      push('Social Media');
      push('Online');
      push('Other');
    } else if (semanticKey === 'work_auth.citizenship_status') {
      push(profile.work_authorization?.citizenship_status);
      if (profile.work_authorization?.us_citizen) {
        push('U.S. Citizen');
        push('US Citizen');
        push('United States Citizen');
        push('I am a U.S. Citizen');
        push('I am a US citizen');
        push('U.S. Citizen or Permanent Resident');
        push('US Citizen or Permanent Resident');
        push('Citizen');
        push('Authorized to work in the United States without sponsorship');
      }
    } else if (semanticKey === 'work_auth.requires_sponsorship') {
      if (profile.work_authorization?.us_citizen && !profile.work_authorization?.requires_sponsorship) {
        // Prefer explicit "US citizen / N/A" option on foreign-national visa dropdowns before plain "No"
        return ['I am a US citizen', 'US citizen', 'Not a foreign national', 'No'];
      }
    } else if (semanticKey === 'defaults.target_season') {
      push(profile.defaults?.target_season);
      push('Summer 2027');
      push('Summer');
    }
    return out;
  }

  function lookupAnswerMemory(label, answersMap) {
    if (!label || !answersMap) return null;
    const norm = JH.normalizeText(label);
    if (!norm || norm.length < 4) return null;
    if (answersMap[norm]?.answer) {
      return { key: norm, value: answersMap[norm].answer };
    }
    // Check high-overlap match (exact normalized containment for slightly reworded questions)
    for (const [k, entry] of Object.entries(answersMap)) {
      if (!entry?.answer || k.length < 12) continue;
      if (norm === k || (norm.length >= 16 && (norm.includes(k) || k.includes(norm)))) {
        return { key: k, value: entry.answer };
      }
    }
    return null;
  }

  // Suggest best resume variant based on role title keywords (only overrides default on strong title match)
  function suggestResumeVariant(profile, jobContext) {
    const resumes = profile?.resumes;
    if (!resumes?.variants?.length) return null;
    const roleLower = (jobContext?.role || '').toLowerCase();
    let bestId = resumes.default || resumes.variants[0].id;
    let bestScore = 0;

    for (const v of resumes.variants) {
      if (v.id === resumes.default) continue;
      let score = 0;
      for (const kw of v.keywords || []) {
        const k = String(kw).toLowerCase().trim();
        if (k.length >= 2 && roleLower.includes(k)) {
          score += 3;
        }
      }
      if (score > bestScore) {
        bestScore = score;
        bestId = v.id;
      }
    }
    return bestId;
  }

  // Alias table for matching user skills against job descriptions cleanly
  const SKILL_ALIASES = {
    postgres: ['postgres', 'postgresql', 'psql'],
    'next.js': ['next.js', 'nextjs'],
    'node.js': ['node.js', 'nodejs'],
    'html/css': ['html/css', 'html', 'css'],
    'linux/unix': ['linux/unix', 'linux', 'unix'],
    'ci/cd': ['ci/cd', 'cicd', 'continuous integration'],
    'c++': ['c++', 'cpp'],
    typescript: ['typescript', 'ts'],
    react: ['react', 'reactjs', 'react.js'],
    rag: ['rag', 'retrieval augmented generation', 'retrieval-augmented'],
  };

  function skillMatchesText(skill, textLower) {
    if (!textLower) return false;
    const key = String(skill || '').trim().toLowerCase();
    if (!key) return false;
    const variants = SKILL_ALIASES[key] || [key];
    for (const v of variants) {
      if (v.length <= 2 && v !== 'ts' && v !== 'go') continue;
      // Use boundary-aware regex that handles symbols like C++, CI/CD, Next.js
      const escaped = JH.escapeRegex(v);
      const re = new RegExp(`(?:^|[^a-z0-9])${escaped}(?:$|[^a-z0-9])`, 'i');
      if (re.test(textLower)) return true;
    }
    return false;
  }

  /**
   * Pick up to `maxCount` (default 10) tailored skills from `profile.skills`:
   *   1. Skills mentioned in the job title / job description first (in profile priority order)
   *   2. Remaining slots padded with top default skills from `profile.skills`
   * Also returns `remaining` so the user can 1-click swap in the next top skill.
   */
  function selectTailoredSkills(profile, jobContext, maxCount = 10, excludeSet = new Set()) {
    const pool = Array.isArray(profile?.skills)
      ? profile.skills.map((s) => String(s || '').trim()).filter(Boolean)
      : [];
    const hay = `${jobContext?.role || ''}\n${jobContext?.jobDescription || ''}`.toLowerCase();
    const matched = [];
    const fallback = [];

    for (const s of pool) {
      if (excludeSet.has(JH.normalizeText(s))) continue;
      if (skillMatchesText(s, hay)) matched.push(s);
      else fallback.push(s);
    }

    const ordered = matched.concat(fallback);
    return {
      selected: ordered.slice(0, maxCount),
      matched: matched.slice(0, maxCount),
      remaining: ordered.slice(maxCount),
      allOrdered: ordered,
    };
  }

  JH.TEXT_ONLY_KEYS = TEXT_ONLY_KEYS;
  JH.buildFieldInfo = buildFieldInfo;
  JH.mapSemanticKey = mapSemanticKey;
  JH.resolveSemanticValue = resolveSemanticValue;
  JH.resolveCandidateValues = resolveCandidateValues;
  JH.lookupAnswerMemory = lookupAnswerMemory;
  JH.suggestResumeVariant = suggestResumeVariant;
  JH.selectTailoredSkills = selectTailoredSkills;
})();
