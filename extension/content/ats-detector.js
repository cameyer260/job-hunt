// Detects ATS platform (including embedded iframes / custom career domains),
// extracts job metadata (company, role, location, JD excerpt), and spots confirmation screens.
(() => {
  const JH = (window.JH = window.JH || {});

  function detectAts() {
    const host = location.hostname.toLowerCase();
    const path = `${location.pathname} ${location.search}`.toLowerCase();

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
    if (JH.matchesDomain(host, 'workable.com')) return 'Workable';
    if (JH.matchesDomain(host, 'smartrecruiters.com')) return 'SmartRecruiters';
    if (JH.matchesDomain(host, 'bamboohr.com')) return 'BambooHR';
    if (JH.matchesDomain(host, 'jobvite.com')) return 'Jobvite';
    if (JH.matchesDomain(host, 'ultipro.com') || JH.matchesDomain(host, 'ukg.net')) return 'UKG';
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
    if (/icims\.com/.test(embeddedUrls)) return 'iCIMS';

    // Check if local test fixture declares data-jh-fixture-ats
    const fixtureAts = document.documentElement.getAttribute('data-jh-fixture-ats');
    if (fixtureAts) return fixtureAts;

    if (/apply|career|job|recruit|intern|position|application/.test(path)) {
      return 'Generic';
    }
    return null;
  }

  function hasApplicationForm() {
    const inputs = Array.from(
      document.querySelectorAll('input:not([type="hidden"]):not([type="search"]), textarea, select, button[aria-haspopup="listbox"]')
    ).filter((el) => JH.isVisible(el));
    if (inputs.length >= 2) return true;
    // Also detect pages hosting an embedded ATS iframe
    const atsFrame = document.querySelector(
      'iframe[src*="greenhouse"], iframe[src*="ashby"], iframe[src*="lever"], iframe[src*="icims"], iframe[id*="icims"]'
    );
    return Boolean(atsFrame);
  }

  function isJobApplicationPage() {
    const ats = detectAts();
    if (!ats) return false;
    if (ats !== 'Generic') return true;
    // For Generic pages, require recognizable job-application signals so we don't show UI on random sites
    const hay = `${location.pathname} ${document.title}`.toLowerCase();
    const hasJobWords = /\b(apply|application|job|career|intern|position|resume|candidate)\b/.test(hay);
    const hasResumeOrAppFields = Boolean(
      document.querySelector('input[type="file"], input[name*="resume" i], input[name*="linkedin" i], input[autocomplete="given-name"]')
    );
    return hasJobWords && (hasApplicationForm() || hasResumeOrAppFields);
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
      const logoAlt = document.querySelector('[data-automation-id="companyLogo"] img, header img[alt]')?.getAttribute('alt')?.trim();
      if (logoAlt && !/workday|logo/i.test(logoAlt)) return logoAlt;
      if (sub && !/^wd\d+$/i.test(sub)) {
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
    if (ats === 'Lever') {
      const m = location.pathname.match(/^\/([^/]+)\//);
      if (m) return m[1].replace(/[-_]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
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
    /^(apply|my information|my experience|application|thank you.*|application\s+(submitted|received|complete).*|confirmation|congratulations.*|success!?)$/i;

  function extractRole(ats) {
    const selectors = [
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
    const cleaned = title.replace(/^Job Application for\s+/i, '').replace(/\s+at\s+.+$/i, '').trim();
    return CONFIRMATION_ROLE_RE.test(cleaned) ? '' : cleaned;
  }

  function extractLocation() {
    const sel = document.querySelector(
      '[data-automation-id="locations"], .location, .posting-categories .location, [class*="job-location"]'
    );
    if (sel && JH.txt(sel)) {
      return JH.txt(sel).replace(/^locations?\s*:?\s*/i, '').slice(0, 100);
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
    const hasOpenForm = document.querySelectorAll('input[type="text"], input[type="email"], textarea').length >= 3;
    return (urlSignal || textSignal) && !hasOpenForm;
  }

  function extractJobContext() {
    const ats = detectAts() || 'Generic';
    const company = extractCompany(ats);
    const role = extractRole(ats);
    const loc = extractLocation();
    let jobDescription = extractJobDescription();

    // Persist JD & metadata per-origin in sessionStorage so multi-step flows (Workday Steps 2-3)
    // and post-submit confirmation screens keep company, role, and job description.
    const cacheKey = `jh-job-ctx:${location.hostname}`;
    let finalCompany = company;
    let finalRole = role;
    let finalLoc = loc;
    try {
      const cached = JSON.parse(sessionStorage.getItem(cacheKey) || 'null');
      const freshCache = cached && Date.now() - (cached.ts || 0) < 3 * 3600 * 1000 ? cached : null;
      if (!finalRole && freshCache?.role) finalRole = freshCache.role;
      if (!finalCompany && freshCache?.company) finalCompany = freshCache.company;
      if (!finalLoc && freshCache?.location) finalLoc = freshCache.location;
      if (!jobDescription && freshCache?.jobDescription) jobDescription = freshCache.jobDescription;

      if (finalRole || (jobDescription && jobDescription.length >= 25)) {
        sessionStorage.setItem(
          cacheKey,
          JSON.stringify({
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
      url: location.href,
      company: finalCompany,
      role: finalRole,
      location: finalLoc,
      jobDescription,
    };
  }

  JH.detectAts = detectAts;
  JH.hasApplicationForm = hasApplicationForm;
  JH.isJobApplicationPage = isJobApplicationPage;
  JH.extractJobContext = extractJobContext;
  JH.detectConfirmationScreen = detectConfirmationScreen;
})();
