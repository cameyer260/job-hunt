// Dedicated Workday adapter (`*.myworkdayjobs.com` / `*.myworkdaysite.com`)
// Uses `data-automation-id` selectors + MAIN-world React fiber handlers for:
// - My Information (source, previous worker, legal name, address, state dropdown, phone device + number)
// - My Experience (repeating Work Experience & Education panels with segmented Month/Year dates,
//   searchable School/Field of Study typeaheads, LinkedIn/websites, Resume PDF upload)
// - Application Questions, Voluntary Disclosures & Self-Identify (prompt dropdowns, radios, checkboxes,
//   Hispanic/Latino + Race fallback, signature name + today's date)
// Never clicks Submit.
(() => {
  const JH = (window.JH = window.JH || {});
  JH.adapters = JH.adapters || {};

  function detectWorkdayStep() {
    const active = document.querySelector(
      '[data-automation-id="progressBarActiveStep"], [aria-current="step"]'
    );
    const activeText = JH.txt(active);
    if (activeText) return activeText;
    const h2 = JH.txt(document.querySelector('[data-automation-id="applyFlowPage"] h2, h2'));
    return h2 || 'Workday';
  }

  function findByDaid(daid, root = document) {
    return root.querySelector(`[data-automation-id="${CSS.escape(daid)}"]`);
  }

  function findAllByDaid(daid, root = document) {
    return Array.from(root.querySelectorAll(`[data-automation-id="${CSS.escape(daid)}"]`));
  }

  function findSectionByHeading(headingRe) {
    const headings = Array.from(document.querySelectorAll('h2, h3, h4, [role="heading"]')).filter(JH.isVisible);
    for (const h of headings) {
      if (!headingRe.test(JH.txt(h))) continue;
      let cur = h.parentElement;
      for (let d = 0; d < 4 && cur && cur !== document.body; d++) {
        const hasControls =
          Boolean(cur.querySelector('input, textarea, [data-automation-id="Add"], [data-automation-id="add-button"]')) ||
          Array.from(cur.querySelectorAll('button')).some((b) => /^\s*add(\s+another)?\s*$/i.test(JH.txt(b)));
        if (hasControls) {
          const majorHeadings = Array.from(cur.querySelectorAll('h2, h3, h4, [role="heading"]')).filter((x) =>
            /^(work experience|education|academic experience|languages|skills|resume|websites?)/i.test(JH.txt(x))
          );
          if (majorHeadings.length <= 1) return cur;
        }
        cur = cur.parentElement;
      }
    }
    return null;
  }

  function findSectionForInputs(inputSelector, headingRe, legacyDaid) {
    const byDaid = findByDaid(legacyDaid);
    if (byDaid && JH.isVisible(byDaid)) return byDaid;
    const byHeading = findSectionByHeading(headingRe);
    if (byHeading) return byHeading;
    const first = document.querySelector(inputSelector);
    if (first && JH.isVisible(first)) {
      let cur = first.parentElement;
      for (let d = 0; d < 6 && cur && cur !== document.body; d++) {
        if (
          Array.from(cur.querySelectorAll('button')).some((b) => /^\s*add(\s+another)?\s*$/i.test(JH.txt(b))) ||
          cur.tagName === 'SECTION'
        ) {
          const majorHeadings = Array.from(cur.querySelectorAll('h2, h3, h4, [role="heading"]')).filter((x) =>
            /^(work experience|education|academic experience|languages|skills|resume|websites?)/i.test(JH.txt(x))
          );
          if (majorHeadings.length <= 1) return cur;
        }
        cur = cur.parentElement;
      }
      return first.closest('section, fieldset, form') || first.parentElement;
    }
    return null;
  }

  async function fillSegmentedDate(container, month, year, directInputs = null, day = null) {
    JH.throwIfCancelled();
    let touched = false;
    const monthInput =
      directInputs?.month ||
      container?.querySelector('[data-automation-id="dateSectionMonth-input"], input[aria-label*="Month" i], input[placeholder*="MM" i]');
    const dayInput =
      directInputs?.day ||
      container?.querySelector('[data-automation-id="dateSectionDay-input"], input[aria-label*="Day" i]');
    const yearInput =
      directInputs?.year ||
      container?.querySelector('[data-automation-id="dateSectionYear-input"], input[aria-label*="Year" i], input[placeholder*="YYYY" i]');

    // Fill each spinbutton segment with `noBlur: true` and yield between segments so React commits
    // Month (and Day) + Year state BEFORE a single final blur triggers Workday's date validator.
    let lastTouched = null;
    if (month && monthInput && JH.isVisible(monthInput)) {
      const mm = String(month).padStart(2, '0');
      JH.setTextValue(monthInput, mm, { noBlur: true });
      lastTouched = monthInput;
      touched = true;
      await JH.fillSleep(60);
    }
    if (day && dayInput && JH.isVisible(dayInput)) {
      const dd = String(day).padStart(2, '0');
      JH.setTextValue(dayInput, dd, { noBlur: true });
      lastTouched = dayInput;
      touched = true;
      await JH.fillSleep(60);
    }
    if (year && yearInput && JH.isVisible(yearInput)) {
      JH.setTextValue(yearInput, String(year), { noBlur: true });
      lastTouched = yearInput;
      touched = true;
      await JH.fillSleep(80);
    }
    if (lastTouched) {
      JH.bridgeCall(lastTouched, 'blur');
      await JH.fillSleep(30);
    }
    return touched;
  }

  async function fillWorkdayPromptBySelector(selector, candidates, label, trace, skipElements, opts = {}) {
    JH.throwIfCancelled();
    const el = document.querySelector(selector);
    if (!el || !JH.isVisible(el)) return null;
    skipElements.add(el);
    // Already selected? (unless overriding a known Workday default like "Landline")
    const cur = el.tagName === 'SELECT' ? (el.options?.[el.selectedIndex]?.text || '') : JH.txt(el);
    const isPlaceholder = !cur || /^(select one|select|choose|--)$/i.test(cur.trim());
    const curNorm = JH.normalizeText(cur);
    const wantsOverride =
      Array.isArray(opts.overrideDefaults) &&
      opts.overrideDefaults.some((d) => curNorm === JH.normalizeText(d)) &&
      !candidates.some((c) => c && JH.normalizeText(c) === curNorm);
    if (!isPlaceholder && !wantsOverride) return null;

    const res =
      el.tagName === 'SELECT'
        ? JH.setNativeSelect(el, candidates, label)
        : await JH.setWorkdayPromptButton(el, candidates, label);
    const rec = {
      el,
      label,
      widget: el.tagName === 'SELECT' ? 'select' : 'wdselect',
      source: 'rule:workday',
      expected: res.selectedText || candidates[0],
      status: res.ok ? 'filled' : 'failed',
      reason: res.reason,
      available: res.available,
      selector,
    };
    trace.push(rec);
    return res.ok ? rec : null;
  }

  async function fillMyInformation(profile, trace, skipElements, filledRecords) {
    const P = profile.personal || {};
    const D = profile.defaults || {};

    // 1. "How Did You Hear About Us?" (often a searchable multiselect input in Workday)
    const sourceInput = document.querySelector(
      '[data-automation-id="sourceSection"] input, input[data-automation-id="searchBox"][id*="source"], input[id*="source--source"]'
    );
    if (sourceInput && JH.isVisible(sourceInput)) {
      skipElements.add(sourceInput);
      const multiBox = sourceInput.closest('[data-automation-id="multiSelectContainer"]');
      const alreadyChip = multiBox?.querySelector('[data-automation-id="selectedItem"]');
      if (!alreadyChip && !sourceInput.value) {
        const sourceCandidates = JH.resolveCandidateValues(
          'defaults.how_did_you_hear',
          D.how_did_you_hear || 'LinkedIn',
          profile
        );
        const res = await JH.setWorkdaySearchable(
          sourceInput,
          sourceCandidates,
          'How Did You Hear About Us?'
        );
        // Workday sometimes opens a second sub-option level after clicking a parent category
        if (res.ok) {
          await JH.fillSleep(300);
          const hasChip = Boolean(multiBox?.querySelector('[data-automation-id="selectedItem"]'));
          if (!hasChip) {
            const subOpts = Array.from(document.querySelectorAll('[data-automation-id="promptOption"]')).filter(JH.isVisible);
            if (subOpts.length) {
              const subMatch = JH.pickBestOption(subOpts, sourceCandidates, 'Source Sub-option') || subOpts[0];
              if (subMatch) JH.mouseClick(subMatch);
            }
          }
        }
        trace.push({
          label: 'How Did You Hear About Us?',
          widget: 'wdsearch',
          source: 'rule:workday',
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          available: res.available,
          selected: res.selectedText,
          selector: JH.describeElementSelector(sourceInput),
        });
      }
    }

    // 2. Previously worked here radio (`candidateIsPreviousWorker` / `[data-automation-id*="previousWorker"]`)
    const prevRadios = Array.from(
      document.querySelectorAll(
        '[data-automation-id*="previousWorker" i] input[type="radio"], input[type="radio"][name*="previousWorker" i], input[type="radio"][id*="previousWorker" i]'
      )
    ).filter(JH.isVisible);
    if (prevRadios.length && !prevRadios.some((r) => r.checked)) {
      const res = JH.setRadioGroup(prevRadios, [D.previously_worked_here || 'No'], 'Previously worked here');
      prevRadios.forEach((r) => skipElements.add(r));
      trace.push({
        label: 'Previously worked for company',
        widget: 'radio',
        source: 'rule:workday',
        status: res.ok ? 'filled' : 'failed',
        selected: res.selectedText,
      });
    }

    // 3. Canonical Workday My Information text inputs
    const textPairs = [
      ['legalNameSection_firstName', P.first_name, 'First Name', 'personal.first_name'],
      ['legalNameSection_lastName', P.last_name, 'Last Name', 'personal.last_name'],
      ['preferredNameSection_firstName', P.preferred_name, 'Preferred First Name', 'personal.preferred_name'],
      ['addressSection_addressLine1', P.address_line1, 'Address Line 1', 'personal.address_line1'],
      ['addressSection_addressLine2', P.address_line2, 'Address Line 2', 'personal.address_line2'],
      ['addressSection_city', P.city, 'City', 'personal.city'],
      ['addressSection_postalCode', P.postal_code, 'Postal Code', 'personal.postal_code'],
      ['phone-number', P.phone, 'Phone Number', 'personal.phone'],
      ['email', P.email, 'Email', 'personal.email'],
    ];

    for (const [daid, val, label, key] of textPairs) {
      JH.throwIfCancelled();
      if (!val) continue;
      const el = findByDaid(daid);
      if (!el || el.tagName !== 'INPUT' || !JH.isVisible(el) || (el.value && el.value.trim())) continue;
      JH.setTextValue(el, val);
      skipElements.add(el);
      const rec = {
        el,
        label,
        widget: 'text',
        semanticKey: key,
        source: 'rule:workday',
        expected: val,
        status: 'filled',
        selector: `[data-automation-id="${daid}"]`,
      };
      trace.push(rec);
      filledRecords.push(rec);
    }

    // 4. Workday My Information prompt dropdowns (Country, State, Phone Device Type)
    if (P.country) {
      const rec = await fillWorkdayPromptBySelector(
        '[data-automation-id="countryDropdown"]',
        [P.country, 'United States of America', 'United States'],
        'Country',
        trace,
        skipElements
      );
      if (rec) filledRecords.push(rec);
    }
    if (P.state || P.state_abbr) {
      const rec = await fillWorkdayPromptBySelector(
        '[data-automation-id="addressSection_countryRegion"]',
        [P.state, P.state_abbr],
        'State',
        trace,
        skipElements
      );
      if (rec) filledRecords.push(rec);
    }
    {
      const wantDevice = P.phone_device_type || 'Mobile';
      const deviceCandidates =
        wantDevice.toLowerCase() === 'mobile'
          ? ['Mobile', 'Cell', 'Mobile Phone']
          : [wantDevice, 'Mobile', 'Cell'];
      const rec = await fillWorkdayPromptBySelector(
        '[data-automation-id="phone-device-type"], button[name="phoneType"], button[id*="phoneType"], select[name="phoneType"], select[id*="phoneType"]',
        deviceCandidates,
        'Phone Device Type',
        trace,
        skipElements,
        { overrideDefaults: ['Landline', 'Home', 'Work', 'Business'] }
      );
      if (rec) filledRecords.push(rec);
    }
  }

  async function fillRepeatingWorkExperience(profile, trace, skipElements, filledRecords) {
    const section = findSectionForInputs(
      'input[name="jobTitle"], input[id*="--jobTitle"], [data-automation-id="jobTitle"]',
      /^work\s+experience$/i,
      'workExperienceSection'
    );
    const jobs = profile.experience || [];
    if (!section || !jobs.length) return;

    const getJobTitles = () =>
      Array.from(
        section.querySelectorAll('[data-automation-id="jobTitle"], input[name="jobTitle"], input[id*="--jobTitle"]')
      ).filter(JH.isVisible);

    // Count existing work experience panels (supports both legacy data-automation-id and modern WD115 id prefixes)
    const getPanels = () => {
      const byDaid = Array.from(section.querySelectorAll('[data-automation-id^="workExperience-"]')).filter(JH.isVisible);
      if (byDaid.length) return byDaid;
      return getJobTitles()
        .map((inp) => {
          const m = (inp.id || '').match(/^(workExperience-\d+)--/);
          if (m) {
            let p = inp.parentElement;
            for (let k = 0; k < 8 && p && p !== section; k++) {
              const hasSibling = p.querySelector(
                `[id^="${CSS.escape(m[1])}--companyName"], [id^="${CSS.escape(m[1])}--roleDescription"], [name="companyName"]`
              );
              if (hasSibling && p.querySelectorAll('input[name="jobTitle"], input[id*="--jobTitle"]').length === 1) {
                return p;
              }
              p = p.parentElement;
            }
          }
          return inp.closest('[data-automation-id^="workExperience"], fieldset, section, div');
        })
        .filter(Boolean);
    };

    // Always mark existing work-experience inputs as owned by Workday adapter so Generic.fill
    // never drops home address into a job's Location field
    section.querySelectorAll('input, textarea, select').forEach((el) => {
      if (/workExperience|jobTitle|companyName|roleDescription|startDate|endDate|currentlyWork/i.test(`${el.id} ${el.name} ${el.getAttribute('data-automation-id') || ''}`)) {
        skipElements.add(el);
      }
    });

    // If panels already contain job titles, don't duplicate entries on repeat clicks
    const alreadyFilledCount = getJobTitles().filter((i) => i.value && i.value.trim()).length;
    if (alreadyFilledCount >= jobs.length) return;

    for (let idx = alreadyFilledCount; idx < jobs.length; idx++) {
      JH.throwIfCancelled();
      const job = jobs[idx];
      let panels = getPanels();
      if (panels.length <= idx) {
        const addBtn =
          section.querySelector('[data-automation-id="Add"], [data-automation-id="add-button"], button[aria-label*="Add Work Experience" i]') ||
          Array.from(section.querySelectorAll('button')).find((b) => /^\s*add(\s+another)?\s*$/i.test(JH.txt(b)));
        if (!addBtn) break;
        JH.mouseClick(addBtn);
        await JH.fillSleep(450);
        panels = getPanels();
      }

      const panel = panels[idx] || panels[panels.length - 1] || section;
      const setInPanel = (sel, val, label) => {
        if (!val) return;
        const els = Array.from(panel.querySelectorAll(sel)).filter(JH.isVisible);
        const el = els[els.length - 1];
        if (!el) return;
        JH.setTextValue(el, val);
        skipElements.add(el);
        const rec = {
          el,
          label: `Work[${idx + 1}] ${label}`,
          widget: el.tagName === 'TEXTAREA' ? 'textarea' : 'text',
          source: 'rule:workday',
          expected: val,
          status: 'filled',
          selector: JH.describeElementSelector(el),
        };
        trace.push(rec);
        filledRecords.push(rec);
      };

      setInPanel('[data-automation-id="jobTitle"], input[name="jobTitle"], input[id*="--jobTitle"]', job.title, 'Job Title');
      setInPanel('[data-automation-id="company"], input[name="companyName"], input[id*="--companyName"]', job.company, 'Company');
      setInPanel('[data-automation-id="location"], input[name="location"], input[id*="--location"]', job.location, 'Location');

      const curCb = Array.from(
        panel.querySelectorAll(
          '[data-automation-id="currentlyWorkHere"], input[type="checkbox"][name*="currentlyWork" i], input[type="checkbox"][id*="currentlyWork" i]'
        )
      ).pop();
      if (curCb && JH.isVisible(curCb)) {
        skipElements.add(curCb);
        if (Boolean(curCb.checked) !== Boolean(job.currently_working)) {
          JH.mouseClick(curCb);
          if (Boolean(curCb.checked) !== Boolean(job.currently_working)) curCb.click();
        }
      }

      const startBox = findAllByDaid('formField-startDate', panel).pop();
      const startMonth = panel.querySelector('input[id*="--startDate-dateSectionMonth-input"]');
      const startYear = panel.querySelector('input[id*="--startDate-dateSectionYear-input"]');
      if (startBox || startMonth || startYear) {
        await fillSegmentedDate(startBox, job.start_month, job.start_year, { month: startMonth, year: startYear });
        if (startBox) startBox.querySelectorAll('input').forEach((i) => skipElements.add(i));
        if (startMonth) skipElements.add(startMonth);
        if (startYear) skipElements.add(startYear);
      }
      if (!job.currently_working) {
        const endBox = findAllByDaid('formField-endDate', panel).pop();
        const endMonth = panel.querySelector('input[id*="--endDate-dateSectionMonth-input"]');
        const endYear = panel.querySelector('input[id*="--endDate-dateSectionYear-input"]');
        if (endBox || endMonth || endYear) {
          await fillSegmentedDate(endBox, job.end_month, job.end_year, { month: endMonth, year: endYear });
          if (endBox) endBox.querySelectorAll('input').forEach((i) => skipElements.add(i));
          if (endMonth) skipElements.add(endMonth);
          if (endYear) skipElements.add(endYear);
        }
      }

      setInPanel(
        '[data-automation-id="description"], textarea[name="roleDescription"], textarea[id*="--roleDescription"]',
        job.description,
        'Role Description'
      );
      panel.querySelectorAll('input, textarea, select').forEach((el) => skipElements.add(el));
    }
  }

  async function fillRepeatingEducation(profile, trace, skipElements, filledRecords) {
    const section = findSectionForInputs(
      'input[id^="education-"], [data-automation-id="school"], [data-automation-id="formField-school"] input',
      /^(education|academic\s+experience)$/i,
      'educationSection'
    );
    const schools = profile.education || [];
    if (!section || !schools.length) return;

    const existingFilled = section.querySelectorAll(
      '[data-automation-id="school"], [data-automation-id="formField-school"] input, input[name="school"], input[name="schoolName"], input[id*="--school"]'
    );
    const alreadyHasSchool = Array.from(existingFilled).some((i) => i.value && i.value.trim());
    const alreadyChip = section.querySelector(
      '[data-automation-id="formField-school"] [data-automation-id="selectedItem"], [id*="school" i] [data-automation-id="selectedItem"]'
    );
    if (alreadyHasSchool || alreadyChip) return;

    for (let idx = 0; idx < schools.length; idx++) {
      JH.throwIfCancelled();
      const edu = schools[idx];
      const getPanels = () => {
        const byDaid = Array.from(section.querySelectorAll('[data-automation-id^="education-"]')).filter(JH.isVisible);
        if (byDaid.length) return byDaid;
        const byFkit = Array.from(section.querySelectorAll('[data-fkit-id^="education-"][data-fkit-id$="--null"]')).filter(JH.isVisible);
        if (byFkit.length) return byFkit;
        const schoolInputs = Array.from(
          section.querySelectorAll(
            '[data-automation-id="school"], input[name="school"], input[name="schoolName"], input[id*="--school"], [data-automation-id="formField-school"] input[data-automation-id="searchBox"], [data-automation-id="formField-schoolName"] input[data-automation-id="searchBox"]'
          )
        ).filter(JH.isVisible);
        return schoolInputs
          .map((inp) => {
            const m = (inp.id || '').match(/^(education-\d+)--/);
            if (m) {
              let p = inp.parentElement;
              for (let k = 0; k < 8 && p && p !== section; k++) {
                const hasSibling = p.querySelector(
                  `[id^="${CSS.escape(m[1])}--degree"], [id^="${CSS.escape(m[1])}--fieldOfStudy"], [name="degree"], [data-automation-id="formField-degree"]`
                );
                if (hasSibling) return p;
                p = p.parentElement;
              }
            }
            return inp.closest('[data-automation-id^="education"], fieldset, section') || section;
          })
          .filter(Boolean);
      };
      let panels = getPanels();
      if (panels.length <= idx) {
        const addBtn =
          section.querySelector('[data-automation-id="Add"], [data-automation-id="add-button"], button[aria-label*="Add Education" i], button[aria-label*="Add Academic" i]') ||
          Array.from(section.querySelectorAll('button')).find((b) => /^\s*add(\s+another)?\s*$/i.test(JH.txt(b)));
        if (addBtn) {
          JH.mouseClick(addBtn);
          await JH.fillSleep(450);
          panels = getPanels();
        }
      }
      const panel = panels[idx] || panels[panels.length - 1] || section;

      // School: can be either a plain text input OR a searchable multiselect input
      const schoolSearch = panel.querySelector(
        '[data-automation-id="formField-school"] input[data-automation-id="searchBox"], [data-automation-id="formField-schoolName"] input[data-automation-id="searchBox"], input[data-automation-id="searchBox"][id*="school" i]'
      );
      const schoolText = Array.from(
        panel.querySelectorAll('[data-automation-id="school"], input[name="school"], input[name="schoolName"], input[id*="--school"]:not([data-automation-id="searchBox"])')
      ).pop();
      if (schoolSearch && JH.isVisible(schoolSearch)) {
        const res = await JH.setWorkdaySearchable(schoolSearch, [edu.school], 'School');
        skipElements.add(schoolSearch);
        trace.push({ label: 'Education School', widget: 'wdsearch', source: 'rule:workday', status: res.ok ? 'filled' : 'failed', selected: res.selectedText, reason: res.reason });
      } else if (schoolText && JH.isVisible(schoolText)) {
        JH.setTextValue(schoolText, edu.school);
        skipElements.add(schoolText);
        const rec = { el: schoolText, label: 'Education School', widget: 'text', source: 'rule:workday', expected: edu.school, status: 'filled' };
        trace.push(rec);
        filledRecords.push(rec);
      }

      // Degree prompt dropdown
      const degreeBtn = Array.from(
        panel.querySelectorAll('[data-automation-id="degree"], button[name="degree"], button[id*="--degree"]')
      ).pop();
      if (degreeBtn && JH.isVisible(degreeBtn)) {
        const res = await JH.setWorkdayPromptButton(
          degreeBtn,
          [edu.degree, edu.degree_level, "Bachelor's Degree", 'Bachelor of Science', 'BS'],
          'Degree'
        );
        skipElements.add(degreeBtn);
        trace.push({ label: 'Education Degree', widget: 'wdselect', source: 'rule:workday', status: res.ok ? 'filled' : 'failed', selected: res.selectedText, reason: res.reason });
      }

      // Field of Study searchable input (WD115 uses `data-uxi-widget-type="selectinput"` inside multiSelectContainer)
      const fosSearch = panel.querySelector(
        '[data-automation-id="formField-fieldOfStudy"] input, [data-automation-id="fieldOfStudy"] input, input[id*="fieldOfStudy" i]'
      );
      if (fosSearch && JH.isVisible(fosSearch) && edu.field_of_study) {
        const isMulti = Boolean(
          fosSearch.closest('[data-automation-id="multiSelectContainer"]') ||
          fosSearch.getAttribute('data-uxi-widget-type') === 'selectinput' ||
          fosSearch.getAttribute('data-automation-id') === 'searchBox'
        );
        skipElements.add(fosSearch);
        if (isMulti) {
          const alreadyFosChip = fosSearch
            .closest('[data-automation-id="multiSelectContainer"]')
            ?.querySelector('[data-automation-id="selectedItem"]');
          if (!alreadyFosChip) {
            const res = await JH.setWorkdaySearchable(fosSearch, [edu.field_of_study], 'Field of Study');
            // Close the multiselect popup so it doesn't stay hovering open over GPA / the form
            fosSearch.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
            document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
            JH.bridgeCall(fosSearch, 'blur');
            trace.push({
              label: 'Field of Study',
              widget: 'wdsearch',
              source: 'rule:workday',
              status: res.ok ? 'filled' : 'failed',
              selected: res.selectedText,
              reason: res.reason,
              available: res.available,
              selector: JH.describeElementSelector(fosSearch),
            });
          }
        } else if (!fosSearch.value) {
          JH.setTextValue(fosSearch, edu.field_of_study);
          const rec = { el: fosSearch, label: 'Field of Study', widget: 'text', source: 'rule:workday', expected: edu.field_of_study, status: 'filled' };
          trace.push(rec);
          filledRecords.push(rec);
        }
      }

      // GPA ("Overall Result (GPA)" uses `name="gradeAverage"` / `id="education-N--gradeAverage"` on WD115)
      const gpaEl = Array.from(
        panel.querySelectorAll(
          '[data-automation-id="gpa"], [data-automation-id="formField-gradeAverage"] input, input[name="gpa"], input[name="gradeAverage"], input[id*="--gpa"], input[id*="--gradeAverage"]'
        )
      ).pop();
      if (gpaEl && JH.isVisible(gpaEl) && edu.gpa) {
        JH.setTextValue(gpaEl, edu.gpa);
        skipElements.add(gpaEl);
        const rec = { el: gpaEl, label: 'GPA', widget: 'text', source: 'rule:workday', expected: edu.gpa, status: 'filled', selector: JH.describeElementSelector(gpaEl) };
        trace.push(rec);
        filledRecords.push(rec);
      }

      // Dates (From / To Year)
      const firstYear = panel.querySelector('[data-automation-id="formField-firstYearAttended"]');
      const firstYearInp = panel.querySelector('input[id*="firstYearAttended" i][id*="Year" i], input[id*="firstYearAttended" i]');
      if ((firstYear || firstYearInp) && edu.start_year) {
        await fillSegmentedDate(firstYear, null, edu.start_year, { year: firstYearInp });
        if (firstYear) firstYear.querySelectorAll('input').forEach((i) => skipElements.add(i));
        if (firstYearInp) skipElements.add(firstYearInp);
      }
      const lastYear = panel.querySelector('[data-automation-id="formField-lastYearAttended"]');
      const lastYearInp = panel.querySelector('input[id*="lastYearAttended" i][id*="Year" i], input[id*="lastYearAttended" i]');
      if ((lastYear || lastYearInp) && edu.end_year) {
        await fillSegmentedDate(lastYear, null, edu.end_year, { year: lastYearInp });
        if (lastYear) lastYear.querySelectorAll('input').forEach((i) => skipElements.add(i));
        if (lastYearInp) skipElements.add(lastYearInp);
      }
      panel.querySelectorAll('input, textarea, select').forEach((el) => skipElements.add(el));
    }
  }

  async function fillWorkdayPromptDropdowns(profile, answers, trace, skipElements, filledRecords) {
    // Handle all remaining Workday prompt dropdown buttons (`button[aria-haspopup="listbox"]`) on
    // Application Questions, Voluntary Disclosures, and Self-Identify steps!
    const buttons = Array.from(
      document.querySelectorAll('button[aria-haspopup="listbox"]')
    ).filter((b) => JH.isVisible(b) && !skipElements.has(b));

    for (const btn of buttons) {
      JH.throwIfCancelled();
      const curText = JH.txt(btn);
      if (curText && !/^(select one|select|choose)$/i.test(curText)) continue;

      const label = JH.getFieldLabel(btn);
      const info = JH.buildFieldInfo(btn, label);
      const resolved = JH.resolveValueForField(btn, info, profile, answers, 'wdselect');
      if (!resolved) {
        trace.push({
          el: btn,
          label: info.rawLabel,
          widget: 'wdselect',
          status: 'skipped_unknown',
          selector: JH.describeElementSelector(btn),
        });
        continue;
      }

      const res = await JH.setWorkdayPromptButton(btn, resolved.candidates, info.rawLabel);
      skipElements.add(btn);
      const rec = {
        el: btn,
        label: info.rawLabel,
        widget: 'wdselect',
        semanticKey: resolved.semanticKey,
        source: resolved.source,
        expected: res.selectedText || resolved.value,
        status: res.ok ? 'filled' : 'failed',
        reason: res.reason,
        available: res.available,
        selector: JH.describeElementSelector(btn),
      };
      trace.push(rec);
      if (res.ok) filledRecords.push(rec);
    }
  }

  const MAX_SKILLS_TO_FILL = 10;
  let lastSkillQueue = { tried: new Set(), ordered: [], sectionPresent: false };

  function findWorkdaySkillsContext() {
    const directInput = document.querySelector('input[data-automation-id="searchBox"][id*="skills" i]');
    const section =
      findByDaid('skillsSection') ||
      findByDaid('formField-skills') ||
      document.querySelector('[data-automation-id*="skills" i]') ||
      directInput?.closest('[data-automation-id="multiSelectContainer"], section, div') ||
      findSectionByHeading(/^skills$/i);
    if (!section || !JH.isVisible(section)) return null;
    const input = directInput && JH.isVisible(directInput)
      ? directInput
      : section.querySelector('input[data-automation-id="searchBox"], input[type="text"], input:not([type])');
    if (!input || !JH.isVisible(input)) return null;
    const existing = new Set(
      Array.from(section.querySelectorAll('[data-automation-id="selectedItem"]'))
        .map((n) => JH.normalizeText(JH.txt(n)))
        .filter(Boolean)
    );
    return { section, input, existing };
  }

  function getNextUnusedSkill() {
    const ctx = findWorkdaySkillsContext();
    if (!ctx) return null;
    for (const s of lastSkillQueue.ordered) {
      const norm = JH.normalizeText(s);
      if (!ctx.existing.has(norm) && !lastSkillQueue.tried.has(norm)) {
        return s;
      }
    }
    return null;
  }

  async function addNextWorkdaySkill(profile, jobContext) {
    const ctx = findWorkdaySkillsContext();
    if (!ctx) return { ok: false, reason: 'No Workday Skills field visible' };
    if (!lastSkillQueue.ordered.length && profile) {
      lastSkillQueue.ordered = JH.selectTailoredSkills(profile, jobContext, MAX_SKILLS_TO_FILL).allOrdered;
    }
    for (const skill of lastSkillQueue.ordered) {
      const norm = JH.normalizeText(skill);
      if (ctx.existing.has(norm) || lastSkillQueue.tried.has(norm)) continue;
      lastSkillQueue.tried.add(norm);
      const res = await JH.setWorkdaySearchable(ctx.input, [skill], 'Skills', {
        strictSkill: true,
        requireChip: true,
      });
      if (res.ok) {
        return {
          ok: true,
          added: res.selectedText || skill,
          nextSkill: getNextUnusedSkill(),
        };
      }
    }
    return { ok: false, reason: 'No more matching skills in autofill.json', nextSkill: null };
  }

  async function fillWorkdaySkills(profile, jobContext, trace, skipElements) {
    const skills = Array.isArray(profile.skills) ? profile.skills.filter(Boolean) : [];
    if (!skills.length) return;

    const ctx = findWorkdaySkillsContext();
    if (!ctx) return;
    const { input, existing } = ctx;
    skipElements.add(input);

    const plan = JH.selectTailoredSkills(profile, jobContext, MAX_SKILLS_TO_FILL, existing);
    lastSkillQueue = {
      tried: new Set(existing),
      ordered: plan.allOrdered,
      sectionPresent: true,
    };

    let chipCount = existing.size;
    if (chipCount >= MAX_SKILLS_TO_FILL) return;

    const added = [];
    // Walk ordered pool (JD-matched skills first, then top defaults) until we reach MAX_SKILLS_TO_FILL (10)
    for (const skill of plan.allOrdered) {
      JH.throwIfCancelled();
      if (chipCount >= MAX_SKILLS_TO_FILL) break;
      const key = String(skill || '').trim().toLowerCase();
      if (existing.has(key) || existing.has(JH.normalizeText(skill))) continue;
      lastSkillQueue.tried.add(JH.normalizeText(skill));
      const res = await JH.setWorkdaySearchable(input, [skill], 'Skills', {
        strictSkill: true,
        requireChip: true,
      });
      if (res.ok) {
        existing.add(JH.normalizeText(res.selectedText || skill));
        existing.add(key);
        chipCount++;
        added.push(res.selectedText || skill);
      }
      await JH.fillSleep(100);
    }

    // Close the Skills search popup cleanly so its option checkboxes don't stay open over the form
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    JH.bridgeCall(input, 'blur');

    if (added.length) {
      trace.push({
        label: 'Workday Skills',
        widget: 'wdsearch',
        source: plan.matched.length ? `rule:workday+jd(${plan.matched.length})` : 'rule:workday',
        status: 'filled',
        selected: added.join(', '),
        selector: JH.describeElementSelector(input),
      });
    }
  }

  async function fillWorkdayQuestionDates(profile, trace, skipElements) {
    const E = (profile.education && profile.education[0]) || {};
    const D = profile.defaults || {};
    const wrappers = Array.from(document.querySelectorAll('[data-automation-id="dateInputWrapper"]')).filter(JH.isVisible);

    for (const wrap of wrappers) {
      JH.throwIfCancelled();
      const monthEl = wrap.querySelector('[data-automation-id="dateSectionMonth-input"]');
      const dayEl = wrap.querySelector('[data-automation-id="dateSectionDay-input"]');
      const yearEl = wrap.querySelector('[data-automation-id="dateSectionYear-input"]');
      const inputs = [monthEl, dayEl, yearEl].filter(Boolean);
      if (!inputs.length || inputs.every((i) => skipElements.has(i))) continue;
      if (inputs.some((i) => i.value && i.value.trim())) continue;

      const fs = wrap.closest('fieldset, [data-automation-id^="formField-"]');
      const legendEl = fs?.querySelector('legend, [data-automation-id="richText"], label');
      const label = JH.txt(legendEl).replace(/\*/g, '').trim();
      if (!label) continue;

      let month = null;
      let day = null;
      let year = null;
      let semanticKey = null;

      if (/\b(expected\s+)?grad(uation)?\s*date\b/i.test(label) && E.end_year) {
        month = E.end_month || 5;
        day = dayEl ? 15 : null;
        year = E.end_year;
        semanticKey = 'education.grad_date';
      } else if (
        /\b(earliest|available|ideal|preferred|desired|expected|anticipated|target|possible)\s+start\s+date\b|\b(date\s+of\s+availability|availability\s+date)\b|\bwhen\s+(can|are)\s+you\s+(able\s+to\s+)?(start|available)\b/i.test(
          label
        ) &&
        D.earliest_start_date
      ) {
        const m = String(D.earliest_start_date).match(/^(\d{4})-(\d{2})-(\d{2})$/);
        if (m) {
          year = Number(m[1]);
          month = Number(m[2]);
          day = dayEl ? Number(m[3]) : null;
          semanticKey = 'defaults.earliest_start_date';
        }
      }

      if (!semanticKey) continue;
      await fillSegmentedDate(wrap, month, year, { month: monthEl, day: dayEl, year: yearEl }, day);
      inputs.forEach((i) => skipElements.add(i));
      const formatted = [
        month ? String(month).padStart(2, '0') : null,
        day ? String(day).padStart(2, '0') : null,
        year ? String(year) : null,
      ]
        .filter(Boolean)
        .join('/');
      trace.push({
        label,
        widget: 'wddate',
        semanticKey,
        source: 'rule:workday',
        expected: formatted,
        status: 'filled',
        selector: JH.describeElementSelector(wrap),
      });
    }
  }

  async function fillWorkdayWebsites(profile, trace, skipElements, filledRecords) {
    const portfolio = (profile.personal?.portfolio || '').trim();
    if (!portfolio) return;

    const section =
      findByDaid('websiteSection') ||
      findByDaid('websitePanelSet') ||
      document.querySelector('[role="group"][aria-labelledby="Websites-section"]') ||
      findSectionForInputs(
        'input[id^="webAddress-"][id*="--url"], [data-automation-id="website"], [data-automation-id="formField-url"] input',
        /^websites?$/i,
        'websiteSection'
      );
    if (!section || !JH.isVisible(section)) return;

    const getUrlInputs = () => {
      const specific = Array.from(
        section.querySelectorAll(
          '[data-automation-id="website"], [data-automation-id="formField-url"] input, input[id^="webAddress-"][id*="--url"], input[name="url"], input[type="url"]'
        )
      ).filter((el) => JH.isVisible(el) && !el.disabled && !el.readOnly);
      if (specific.length) return specific;
      return Array.from(section.querySelectorAll('input[type="text"]:not([data-automation-id="searchBox"])')).filter(
        (el) =>
          JH.isVisible(el) &&
          !el.disabled &&
          !el.readOnly &&
          !el.parentElement?.querySelector('button[aria-haspopup="listbox"]')
      );
    };

    let urlInputs = getUrlInputs();
    urlInputs.forEach((el) => skipElements.add(el));

    // Already populated (e.g. manual entry or repeat Autofill click) — stay idempotent
    if (urlInputs.some((el) => el.value && el.value.trim())) return;

    if (!urlInputs.length) {
      const addBtn =
        section.querySelector(
          '[data-automation-id="Add"], [data-automation-id="add-button"], button[aria-label*="Add Website" i]'
        ) ||
        Array.from(section.querySelectorAll('button')).find(
          (b) => JH.isVisible(b) && /^\s*add(\s+another)?\s*$/i.test(JH.txt(b))
        );
      if (!addBtn) return;
      JH.mouseClick(addBtn);
      for (let attempt = 0; attempt < 3; attempt++) {
        await JH.fillSleep(attempt === 0 ? 450 : 250);
        JH.throwIfCancelled();
        urlInputs = getUrlInputs();
        if (urlInputs.length) break;
      }
    }

    const target = urlInputs.find((el) => !el.value || !el.value.trim());
    if (!target) return;

    JH.setTextValue(target, portfolio);
    skipElements.add(target);
    const rec = {
      el: target,
      label: 'Website URL',
      widget: 'text',
      semanticKey: 'personal.portfolio',
      source: 'rule:workday',
      expected: portfolio,
      status: 'filled',
      selector: JH.describeElementSelector(target),
    };
    trace.push(rec);
    filledRecords.push(rec);
  }

  async function fillWorkdaySelfIdentifyAndExtras(profile, trace, skipElements, filledRecords) {
    const P = profile.personal || {};
    // LinkedIn input on My Experience
    const linkedin = findByDaid('linkedinQuestion');
    if (linkedin && JH.isVisible(linkedin) && !linkedin.value && P.linkedin) {
      JH.setTextValue(linkedin, P.linkedin);
      skipElements.add(linkedin);
      const rec = { el: linkedin, label: 'LinkedIn', widget: 'text', semanticKey: 'personal.linkedin', source: 'rule:workday', expected: P.linkedin, status: 'filled' };
      trace.push(rec);
      filledRecords.push(rec);
    }

    // Self-Identify signature name + today's date (supports both legacy daid and WD115 `selfIdentifiedDisabilityData--*` IDs)
    const sigName =
      findByDaid('name') ||
      document.querySelector('input[id$="--name"][name="name"], [data-fkit-id$="--name"] input[type="text"]');
    if (sigName && sigName.tagName === 'INPUT' && JH.isVisible(sigName) && !sigName.value && P.full_name) {
      JH.setTextValue(sigName, P.full_name);
      skipElements.add(sigName);
      const rec = { el: sigName, label: 'Signature Name', widget: 'text', source: 'rule:workday', expected: P.full_name, status: 'filled', selector: JH.describeElementSelector(sigName) };
      trace.push(rec);
      filledRecords.push(rec);
    }

    const sigDate =
      findByDaid('dateSignedOn') ||
      findByDaid('formField-dateSignedOn') ||
      document.querySelector('[id$="--dateSignedOn"], [data-fkit-id$="--dateSignedOn"]');
    if (sigDate) {
      const now = new Date();
      const monthEl = sigDate.querySelector('[data-automation-id="dateSectionMonth-input"]');
      const dayEl = sigDate.querySelector('[data-automation-id="dateSectionDay-input"]');
      const yearEl = sigDate.querySelector('[data-automation-id="dateSectionYear-input"]');
      const needSign =
        (monthEl && JH.isVisible(monthEl) && !monthEl.value) ||
        (dayEl && JH.isVisible(dayEl) && !dayEl.value) ||
        (yearEl && JH.isVisible(yearEl) && !yearEl.value);
      if (needSign) {
        const mm = now.getMonth() + 1;
        const dd = now.getDate();
        const yyyy = now.getFullYear();
        await fillSegmentedDate(
          sigDate,
          mm,
          yyyy,
          { month: monthEl, day: dayEl, year: yearEl },
          dd
        );
        trace.push({
          label: 'Signature Date',
          widget: 'wddate',
          source: 'rule:workday',
          expected: `${String(mm).padStart(2, '0')}/${String(dd).padStart(2, '0')}/${yyyy}`,
          status: 'filled',
          selector: JH.describeElementSelector(sigDate),
        });
      }
      if (monthEl) skipElements.add(monthEl);
      if (dayEl) skipElements.add(dayEl);
      if (yearEl) skipElements.add(yearEl);
    }
  }

  function readWorkdayValidationGaps() {
    const gaps = [];
    document.querySelectorAll('[aria-invalid="true"]').forEach((el) => {
      if (JH.isVisible(el)) gaps.push(JH.getFieldLabel(el) || JH.describeElementSelector(el));
    });
    document.querySelectorAll('[data-automation-id*="errorMessage"], [data-automation-id="errorBanner"]').forEach((el) => {
      if (JH.isVisible(el)) {
        const t = JH.txt(el);
        if (t) gaps.push(t.slice(0, 120));
      }
    });
    return Array.from(new Set(gaps));
  }

  async function fillWorkday(ctx) {
    const { profile, answers, resumeVariantId, trace } = ctx;
    const skipElements = new Set();
    const filledRecords = [];
    const step = detectWorkdayStep();
    trace.push({ label: `Workday Step: ${step}`, widget: 'meta', status: 'info' });

    await fillMyInformation(profile, trace, skipElements, filledRecords);
    JH.throwIfCancelled();
    await fillRepeatingWorkExperience(profile, trace, skipElements, filledRecords);
    JH.throwIfCancelled();
    await fillRepeatingEducation(profile, trace, skipElements, filledRecords);
    JH.throwIfCancelled();
    await fillWorkdaySkills(profile, ctx.jobContext, trace, skipElements);
    JH.throwIfCancelled();
    await fillWorkdayWebsites(profile, trace, skipElements, filledRecords);
    JH.throwIfCancelled();
    await fillWorkdaySelfIdentifyAndExtras(profile, trace, skipElements, filledRecords);
    JH.throwIfCancelled();
    await fillWorkdayQuestionDates(profile, trace, skipElements);
    JH.throwIfCancelled();
    await fillWorkdayPromptDropdowns(profile, answers, trace, skipElements, filledRecords);
    JH.throwIfCancelled();

    // Run generic sweep for any remaining standard inputs/radios/checkboxes/textareas + Resume PDF upload
    const more = await JH.adapters.Generic.fill({
      ...ctx,
      skipElements,
      resumeVariantId,
    });

    const gaps = readWorkdayValidationGaps();
    if (gaps.length) {
      trace.push({ label: 'Workday Validation Gaps', widget: 'meta', status: 'warning', gaps });
    }

    return filledRecords.concat(more);
  }

  JH.adapters.Workday = {
    name: 'Workday',
    detectStep: detectWorkdayStep,
    readValidationGaps: readWorkdayValidationGaps,
    getNextUnusedSkill,
    addNextSkill: addNextWorkdaySkill,
    fill: fillWorkday,
  };
})();
