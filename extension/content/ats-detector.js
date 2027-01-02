// Detects ATS platform (including embedded iframes / custom career domains),
// extracts job metadata (company, role, location, JD excerpt), and spots confirmation screens.
(() => {
  const JH = (window.JH = window.JH || {});

  const NON_APP_HOSTS = [
    'bing.com',
    'duckduckgo.com',
    'search.yahoo.com',
    'search.brave.com',
    'kagi.com',
    'ecosia.org',
    'startpage.com',
    'chatgpt.com',
    'chat.openai.com',
    'claude.ai',
    'gemini.google.com',
    'perplexity.ai',
    'grok.com',
    'poe.com',
    'youtube.com',
    'reddit.com',
    'github.com',
    'gitlab.com',
    'stackoverflow.com',
    'stackexchange.com',
    'leetcode.com',
    'neetcode.io',
    'wikipedia.org',
    'news.ycombinator.com',
    'x.com',
    'twitter.com',
    'instagram.com',
    'facebook.com',
    'discord.com',
    'slack.com',
    'notion.so',
    'mail.google.com',
    'calendar.google.com',
    'drive.google.com',
    'outlook.live.com',
    'outlook.office.com',
    'medium.com',
    'substack.com',
    'quora.com',
    'twitch.tv',
    'netflix.com',
    'spotify.com',
    'amazon.com',
  ];

  const CANDIDATE_FIELD_RE =
    /\b(resume|cv|curriculum\s+vitae|first\s*name|last\s*name|full\s*name|legal\s*name|email|e-mail|phone|mobile|linkedin|github|portfolio|cover\s*letter|work\s*auth|sponsorship|graduation|gpa|university|school|degree|applicant|candidate)\b/i;

  function isNonApplicationHost(host, pathname) {
    // Dedicated careers/jobs subdomains are always eligible
    if (/^(careers?|jobs?|apply|recruit(?:ing|ment)?|talent|hiring)\./i.test(host)) {
      return false;
    }
    // Google search / top-level google.<tld> except Google's own careers section
    if (/^(www\.)?google\.[a-z.]+$/i.test(host)) {
      return !/^\/about\/careers\b/i.test(pathname);
    }
    // Allow Google Forms (some startups use them for job applications), block Docs/Sheets/Slides
    if (host === 'docs.google.com') {
      return !/^\/forms\b/i.test(pathname);
    }
    return NON_APP_HOSTS.some((d) => JH.matchesDomain(host, d));
  }

  function isSearchControl(el) {
    if (!el) return false;
    if (el.type === 'search') return true;
    if (el.getAttribute('role') === 'searchbox') return true;
    if (el.closest('[role="search"], search')) return true;
    const name = (el.getAttribute('name') || '').toLowerCase();
    if (name === 'q' || name === 'query' || name === 'search') return true;
    const aria = (el.getAttribute('aria-label') || el.getAttribute('title') || '').trim();
    if (/^search(\s|$)/i.test(aria)) return true;
    return false;
  }

  function detectAts() {
    const host = location.hostname.toLowerCase();
    const pathname = location.pathname.toLowerCase();
    const search = location.search.toLowerCase();

    if (
      JH.matchesDomain(host, 'myworkdayjobs.com') ||
      JH.matchesDomain(host, 'myworkdaysite.com') ||
      JH.matchesDomain(host, 'workday.com') ||
      document.querySelector('[data-automation-id="applyFlowPage"], [data-automation-id="jobPostingHeader"], [data-automation-id="legalNameSection_firstName"]')
    ) {
      return 'Workday';
    }
    if (
      JH.matchesDomain(host, 'greenhouse.io') ||
      JH.matchesDomain(host, 'grnh.se') ||
      document.querySelector('#application_form, #grnhse_app, form[action*="greenhouse"]')
    ) {
      return 'Greenhouse';
    }
    if (
      JH.matchesDomain(host, 'ashbyhq.com') ||
      JH.matchesDomain(host, 'ashby.io') ||
      document.querySelector('.ashby-application-form-field-entry, .ashby-job-posting-description')
    ) {
      return 'Ashby';
    }
    if (
      JH.matchesDomain(host, 'lever.co') ||
      document.querySelector('.posting-apply, form.application-form[action*="lever"], .application-question .application-label')
    ) {
      return 'Lever';
    }
    if (
      JH.matchesDomain(host, 'icims.com') ||
      document.querySelector('#iCIMS_JobContent, #icims_content_iframe, form[name="iCIMS_Form"]')
    ) {
      return 'iCIMS';
    }
    if (JH.matchesDomain(host, 'eightfold.ai')) return 'Eightfold';
    if (JH.matchesDomain(host, 'rippling.com')) return 'Rippling';
    if (JH.matchesDomain(host, 'gem.com')) return 'Gem';
    if (JH.matchesDomain(host, 'workable.com')) return 'Workable';
    if (JH.matchesDomain(host, 'smartrecruiters.com')) return 'SmartRecruiters';
    if (JH.matchesDomain(host, 'bamboohr.com')) return 'BambooHR';
    if (JH.matchesDomain(host, 'jobvite.com')) return 'Jobvite';
    if (JH.matchesDomain(host, 'ultipro.com') || JH.matchesDomain(host, 'ukg.net')) return 'UKG';
    if (JH.matchesDomain(host, 'oraclecloud.com')) return 'OracleCloud';
    if (JH.matchesDomain(host, 'taleo.net')) return 'Taleo';
    if (JH.matchesDomain(host, 'successfactors.com') || JH.matchesDomain(host, 'successfactors.eu')) return 'SuccessFactors';
    if (JH.matchesDomain(host, 'paylocity.com')) return 'Paylocity';
    if (JH.matchesDomain(host, 'dayforcehcm.com')) return 'Dayforce';
    if (JH.matchesDomain(host, 'paycomonline.net')) return 'Paycom';
    if (JH.matchesDomain(host, 'breezy.hr')) return 'Breezy';
    if (JH.matchesDomain(host, 'recruitee.com')) return 'Recruitee';
    if (JH.matchesDomain(host, 'applytojob.com')) return 'JazzHR';
    if (JH.matchesDomain(host, 'pinpointhq.com')) return 'Pinpoint';
    if (JH.matchesDomain(host, 'teamtailor.com')) return 'Teamtailor';
    if (JH.matchesDomain(host, 'brassring.com')) return 'BrassRing';
    if (JH.matchesDomain(host, 'amazon.jobs')) return 'Amazon';
    if (JH.matchesDomain(host, 'lifeattiktok.com')) return 'TikTok';

    // Sniff embedded ATS iframes/scripts on custom company career pages
    const embeddedUrls = Array.from(
      document.querySelectorAll('iframe[src], form[action], script[src]')
    )
      .map((el) => (el.getAttribute('src') || el.getAttribute('action') || '').toLowerCase())
      .join(' ');
    if (/greenhouse\.io|grnhse/.test(embeddedUrls)) return 'Greenhouse';
    if (/ashbyhq\.com|ashby\.io/.test(embeddedUrls)) return 'Ashby';
    if (/lever\.co/.test(embeddedUrls)) return 'Lever';
    if (/myworkdayjobs|workday\.com/.test(embeddedUrls)) return 'Workday';
    if (/eightfold\.ai/.test(embeddedUrls)) return 'Eightfold';
    if (/icims\.com/.test(embeddedUrls)) return 'iCIMS';

    // Check if local test fixture declares data-jh-fixture-ats
    const fixtureAts = document.documentElement.getAttribute('data-jh-fixture-ats');
    if (fixtureAts) return fixtureAts;

    // Never fall back to Generic on known search/social/chat/content sites or /search result pages
    if (isNonApplicationHost(host, pathname) || /^\/search(?:\/|$)/.test(pathname)) {
      return null;
    }

    const hostSignal = /(?:^|\.)(careers?|jobs?|apply|recruit(?:ing|ment)?|talent|hiring)\./.test(host);
    const pathSignal = /apply|career|job|recruit|intern|position|application|opening|hiring/.test(pathname);
    // Only check explicit job/application query param keys — never free-text search params like ?q=intern
    const querySignal = /[?&](?:job_?id|req_?id|requisition_?id|position_?id|opening_?id|application_?id|apply|gh_jid)=/.test(search);
    if (hostSignal || pathSignal || querySignal) {
      return 'Generic';
    }
    return null;
  }

  function getVisibleFormInputs() {
    return Array.from(
      document.querySelectorAll(
        'input:not([type="hidden"]):not([type="search"]):not([type="password"]):not([type="submit"]):not([type="button"]):not([type="reset"]):not([type="image"]), textarea, select, button[aria-haspopup="listbox"]'
      )
    ).filter((el) => JH.isVisible(el) && !isSearchControl(el));
  }

  function hasApplicationForm() {
    if (getVisibleFormInputs().length >= 2) return true;
    // Also detect pages hosting an embedded ATS iframe
    const atsFrame = document.querySelector(
      'iframe[src*="greenhouse"], iframe[src*="ashby"], iframe[src*="lever"], iframe[src*="icims"], iframe[id*="icims"]'
    );
    return Boolean(atsFrame);
  }

  function hasCandidateFormFields() {
    if (
      document.querySelector(
        'input[type="file"], input[type="email"], input[type="tel"], input[autocomplete="given-name"], input[autocomplete="family-name"], input[autocomplete="name"], input[autocomplete="email"], input[autocomplete="tel"], iframe[src*="greenhouse"], iframe[src*="ashby"], iframe[src*="lever"], iframe[src*="icims"], iframe[id*="icims"]'
      )
    ) {
      return true;
    }
    const inputs = getVisibleFormInputs();
    return inputs.some((el) => {
      const meta = [
        el.getAttribute('name'),
        el.getAttribute('id'),
        el.getAttribute('placeholder'),
        el.getAttribute('aria-label'),
        JH.getFieldLabel(el),
      ]
        .filter(Boolean)
        .join(' ');
      return CANDIDATE_FIELD_RE.test(meta);
    });
  }

  function isJobApplicationPage() {
    const ats = detectAts();
    if (!ats) return false;
    if (ats !== 'Generic') return true;
    // For Generic pages, require job words + a real form with candidate/contact fields
    const hay = `${location.hostname} ${location.pathname} ${document.title}`.toLowerCase();
    const hasJobWords = /\b(apply|application|job|jobs|career|careers|intern|internship|position|resume|candidate|hiring)\b/.test(hay);
    return hasJobWords && hasApplicationForm() && hasCandidateFormFields();
  }

  function extractCompany(ats) {
    // 1. Explicit meta tags
    const ogSite = document.querySelector('meta[property="og:site_name"]')?.content?.trim();
    if (ogSite && !/greenhouse|ashby|lever|workday|icims|smartrecruiters|workable/i.test(ogSite)) {
      return ogSite;
    }

    // 2. ATS-specific DOM selectors / URL patterns
    if (ats === 'Workday') {
      const sub = location.hostname.split('.')[0];
      const rawLogoAlt = document.querySelector('[data-automation-id="companyLogo"] img, header img[alt]')?.getAttribute('alt')?.trim() || '';
      const cleanedLogo = rawLogoAlt
        .replace(/\s+(?:logo|careers?|home|site)(?:\s+(?:logo|careers?|home|site))*\s*$/i, '')
        .trim();
      if (
        cleanedLogo &&
        !/^(workday|company|logo|home|careers?|jobs?|search(?:\s+for)?\s+jobs?|job\s+search|(?:back|return)\s+to\b.*|sign\s+in|menu|navigation)$/i.test(
          cleanedLogo
        )
      ) {
        return cleanedLogo;
      }
      if (sub && !/^(wd\d+|\d+|localhost)$/i.test(sub)) {
        return sub.replace(/[-_]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
      }
    }
    if (ats === 'Greenhouse') {
      const span = document.querySelector('.company-name');
      if (span && JH.txt(span)) return JH.txt(span).replace(/^at\s+/i, '').trim();
      const m = location.pathname.match(/^\/([^/]+)\/jobs\//);
      if (m) return m[1].replace(/[-_]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
    }
    if (ats === 'Ashby') {
      const m = location.pathname.match(/^\/([^/]+)\//);
      if (m) return m[1].replace(/[-_]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
    }
    if (ats === 'Eightfold') {
      const logoAlt = document.querySelector('header img[alt], nav img[alt], .navbar img[alt]')?.getAttribute('alt')?.trim() || '';
      const cleaned = logoAlt
        .replace(/\s+logo\b.*$/i, '')
        .replace(/\s+(?:careers?|home|site|positions?)(?:\s+(?:careers?|home|site|positions?))*\s*$/i, '')
        .trim();
      if (cleaned && !/^(eightfold|company)$/i.test(cleaned)) return cleaned;
      const sub = location.hostname.split('.')[0].replace(/-(?:va|us|eu|careers|jobs)$/i, '');
      if (sub && sub !== 'apply' && sub !== 'careers') {
        return sub.replace(/[-_]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
      }
    }
    if (ats === 'Lever' || ats === 'Gem') {
      const m = location.pathname.match(/^\/([^/]+)\//);
      if (m) {
        const cleaned = m[1].replace(/^-+|-+$/g, '').replace(/[-_]+/g, ' ').trim();
        if (cleaned) return cleaned.replace(/\b\w/g, (c) => c.toUpperCase());
      }
    }

    // 3. Page title patterns like "Role at Company" or "Company - Role"
    const title = document.title || '';
    const atMatch = title.match(/\bat\s+([^|–—-]+)$/i);
    if (atMatch) return atMatch[1].trim();
    const parts = title.split(/\s*[|–—-]\s*/).filter(Boolean);
    if (parts.length >= 2) {
      const last = parts[parts.length - 1];
      if (!/careers|jobs|application|apply|workday|greenhouse|lever|ashby/i.test(last)) {
        return last.trim();
      }
    }
    return '';
  }

  const CONFIRMATION_ROLE_RE =
    /^(apply|my information|my experience|application(\s+questions|\s+status)?|voluntary\s+disclosures|self\s+identify|review(\s+and\s+submit)?|candidate\s+home|my\s+applications|welcome[\s,!].*|careers|.*\bcareers|thank you.*|application\s+(submitted|received|complete).*|confirmation|congratulations.*|success!?)$/i;

  function extractRole(ats) {
    const selectors =
      ats === 'Workday'
        ? [
            '[data-automation-id="jobPostingHeader"]',
            '[data-automation-id="applyFlowPage"] h2',
            'main h2',
            'h1',
            'h2',
          ]
        : [
            '[data-automation-id="jobPostingHeader"]',
            'h1.app-title',
            '.posting-headline h2',
            '.ashby-job-posting-heading',
            'h1',
            'h2',
          ];
    for (const sel of selectors) {
      const el = document.querySelector(sel);
      if (el && JH.isVisible(el)) {
        const text = JH.txt(el);
        if (text && text.length >= 3 && text.length <= 160 && !CONFIRMATION_ROLE_RE.test(text)) {
          return text;
        }
      }
    }
    const title = (document.title || '').split(/\s*[|–—]\s*/)[0] || '';
    const cleaned = title
      .replace(/^(?:Job Application|Submit application)\s+for\s+/i, '')
      .replace(/\s+at\s+.+$/i, '')
      .trim();
    return CONFIRMATION_ROLE_RE.test(cleaned) ? '' : cleaned;
  }

  function extractLocation(ats) {
    const sel = document.querySelector(
      '[data-automation-id="locations"], .location, .posting-categories .location, [class*="job-location"], [class*="attributesContainer"] [class*="iconLabel"]'
    );
    if (sel && JH.txt(sel)) {
      return JH.txt(sel).replace(/^locations?\s*:?\s*/i, '').slice(0, 100);
    }
    // On Workday `/job/<Location>/<Role_ReqId>` URLs, recover location cleanly from the URL path
    if (ats === 'Workday') {
      const segs = location.pathname.split('/').filter(Boolean);
      const jobIdx = segs.indexOf('job');
      if (jobIdx !== -1 && segs.length >= jobIdx + 3) {
        const locSeg = segs[jobIdx + 1];
        if (locSeg && !/^(apply|applymanually|autofillwithresume|login)$/i.test(locSeg)) {
          try {
            return decodeURIComponent(locSeg).replace(/---/g, ' - ').replace(/-/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 100);
          } catch {
            return locSeg.replace(/-/g, ' ').slice(0, 100);
          }
        }
      }
    }
    return '';
  }

  function extractJobDescription() {
    const containers = [
      ['[data-automation-id="jobPostingDescription"]', 25],
      ['#content .job-post-content', 25],
      ['.ashby-job-posting-description', 25],
      ['.posting-page .content', 25],
      ['[class*="job-description"]', 25],
      ['#content', 120],
      ['main', 120],
    ];
    for (const [sel, minLen] of containers) {
      const el = document.querySelector(sel);
      if (!el) continue;
      const clone = el.cloneNode(true);
      clone.querySelectorAll('form, script, style, #jh-autofill-root, [data-jh-ui="true"]').forEach((n) => n.remove());
      const t = JH.txt(clone);
      if (t.length >= minLen) return t.slice(0, 4000);
    }
    return '';
  }

  function detectConfirmationScreen() {
    const path = `${location.pathname} ${location.search}`.toLowerCase();
    const urlSignal = /confirmation|thank[-_]?you|submitted|success|complete/.test(path);
    const bodyText = (document.body?.innerText || '').slice(0, 4000).toLowerCase();
    const textSignal =
      /thank you for applying|application (has been )?(submitted|received)|we have received your application|your application was submitted|successfully submitted your application/.test(
        bodyText
      );
    const isAuthConfirmation =
      /\b(account\s+(has\s+been\s+)?created|verify\s+your\s+(email|account)|activation\s+email|sign\s*in\s+to\s+continue|create\s+account)\b/.test(
        bodyText
      );
    if (isAuthConfirmation && !textSignal) return false;
    const hasOpenForm = document.querySelectorAll('input[type="text"], input[type="email"], input[type="password"], textarea').length >= 3;
    return (urlSignal || textSignal) && !hasOpenForm;
  }

  function isGenericPostSubmitUrl(url) {
    return /\/(jobTasks\/completed|userHome|candidateHome|confirmation|thank[-_]?you|submitted)\b/i.test(String(url || ''));
  }

  function extractJobContext() {
    const ats = detectAts() || 'Generic';
    const company = extractCompany(ats);
    const isPostSubmitPage = isGenericPostSubmitUrl(location.pathname) || detectConfirmationScreen();
    const role = isPostSubmitPage ? '' : extractRole(ats);
    const loc = extractLocation(ats);
    let jobDescription = extractJobDescription();

    // Persist JD, specific job URL & metadata per-origin in sessionStorage so multi-step flows
    // (Workday Steps 2-7) and generic post-submit screens (`/jobTasks/completed/application`)
    // preserve the real company, role, location, and job posting URL.
    const cacheKey = `jh-job-ctx:${location.hostname}`;
    let finalCompany = company;
    let finalRole = role;
    let finalLoc = loc;
    let finalUrl = location.href;
    try {
      const cached = JSON.parse(sessionStorage.getItem(cacheKey) || 'null');
      const freshCache = cached && Date.now() - (cached.ts || 0) < 3 * 3600 * 1000 ? cached : null;
      if (!finalRole && freshCache?.role) finalRole = freshCache.role;
      if (!finalCompany && freshCache?.company) finalCompany = freshCache.company;
      if (!finalLoc && freshCache?.location) finalLoc = freshCache.location;
      if (!jobDescription && freshCache?.jobDescription) jobDescription = freshCache.jobDescription;
      if (isPostSubmitPage && freshCache?.url && !isGenericPostSubmitUrl(freshCache.url)) {
        finalUrl = freshCache.url;
      }

      if (!isPostSubmitPage && (finalRole || (jobDescription && jobDescription.length >= 25))) {
        sessionStorage.setItem(
          cacheKey,
          JSON.stringify({
            url: !isGenericPostSubmitUrl(location.href) ? location.href : (freshCache?.url || ''),
            company: finalCompany || freshCache?.company || '',
            role: finalRole || freshCache?.role || '',
            location: finalLoc || freshCache?.location || '',
            jobDescription: jobDescription || freshCache?.jobDescription || '',
            ts: Date.now(),
          })
        );
      }
    } catch {
      /* ignore storage errors */
    }

    return {
      ats,
      url: finalUrl,
      company: finalCompany,
      role: finalRole,
      location: finalLoc,
      jobDescription,
    };
  }

  JH.detectAts = detectAts;
  JH.isSearchControl = isSearchControl;
  JH.hasApplicationForm = hasApplicationForm;
  JH.isJobApplicationPage = isJobApplicationPage;
  JH.extractJobContext = extractJobContext;
  JH.detectConfirmationScreen = detectConfirmationScreen;
})();
