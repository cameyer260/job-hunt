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

  async function fillSegmentedDate(container, month, year) {
    if (!container) return false;
    let touched = false;
    const monthInput =
      container.querySelector('[data-automation-id="dateSectionMonth-input"], input[aria-label*="Month" i]') ||
      container.querySelector('input[placeholder*="MM" i]');
    const yearInput =
      container.querySelector('[data-automation-id="dateSectionYear-input"], input[aria-label*="Year" i]') ||
      container.querySelector('input[placeholder*="YYYY" i]');

    if (month && monthInput && JH.isVisible(monthInput)) {
      const mm = String(month).padStart(2, '0');
      JH.setTextValue(monthInput, mm);
      touched = true;
    }
    if (year && yearInput && JH.isVisible(yearInput)) {
      JH.setTextValue(yearInput, String(year));
      touched = true;
    }
    return touched;
  }

  async function fillWorkdayPromptBySelector(selector, candidates, label, trace, skipElements) {
    const el = document.querySelector(selector);
    if (!el || !JH.isVisible(el)) return null;
    skipElements.add(el);
    // Already selected? (button text isn't "Select One")
    const cur = JH.txt(el);
    if (cur && !/^(select one|select|choose)$/i.test(cur)) return null;

    const res = await JH.setWorkdayPromptButton(el, candidates, label);
    const rec = {
      el,
      label,
      widget: 'wdselect',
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
    if (sourceInput && JH.isVisible(sourceInput) && !sourceInput.value) {
      const alreadyChip = sourceInput.closest('[data-automation-id="multiSelectContainer"]')?.querySelector('[data-automation-id="selectedItem"]');
      if (!alreadyChip) {
        const res = await JH.setWorkdaySearchable(
          sourceInput,
          [D.how_did_you_hear || 'Job Board', 'LinkedIn', 'Website', 'Online Job Board', 'Career Site'],
          'How Did You Hear About Us?'
        );
        skipElements.add(sourceInput);
        // Workday sometimes opens a second sub-option level after clicking category
        if (res.ok) {
          await JH.sleep(300);
          const subOpts = Array.from(document.querySelectorAll('[data-automation-id="promptOption"]')).filter(JH.isVisible);
          if (subOpts.length) {
            const subMatch = JH.pickBestOption(subOpts, ['LinkedIn', 'Indeed', 'Job Board', 'Other'], 'Source Sub-option') || subOpts[0];
            if (subMatch) JH.mouseClick(subMatch);
          }
        }
        trace.push({
          label: 'How Did You Hear About Us?',
          widget: 'wdsearch',
          source: 'rule:workday',
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          selected: res.selectedText,
          selector: JH.describeElementSelector(sourceInput),
        });
      }
    }

    // 2. Previously worked here radio (`candidateIsPreviousWorker`)
    const prevRadios = Array.from(
      document.querySelectorAll('[data-automation-id="previousWorker"] input[type="radio"], input[name="candidateIsPreviousWorker"]')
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
      const rec = await fillWorkdayPromptBySelector(
        '[data-automation-id="phone-device-type"]',
        [P.phone_device_type || 'Mobile', 'Cell', 'Home'],
        'Phone Device Type',
        trace,
        skipElements
      );
      if (rec) filledRecords.push(rec);
    }
  }

  async function fillRepeatingWorkExperience(profile, trace, skipElements, filledRecords) {
    const section = findByDaid('workExperienceSection');
    const jobs = profile.experience || [];
    if (!section || !jobs.length) return;

    // Count existing work experience panels
    const getPanels = () => {
      const byDaid = Array.from(section.querySelectorAll('[data-automation-id^="workExperience-"]')).filter(JH.isVisible);
      if (byDaid.length) return byDaid;
      // Fallback: count jobTitle inputs
      return findAllByDaid('jobTitle', section)
        .map((inp) => inp.closest('[data-automation-id^="workExperience"], fieldset, section, div'))
        .filter(Boolean);
    };

    const existingPanels = getPanels();
    // If panels already contain job titles, don't duplicate entries on repeat clicks
    const alreadyFilledCount = findAllByDaid('jobTitle', section).filter((i) => i.value && i.value.trim()).length;
    if (alreadyFilledCount >= jobs.length) return;

    for (let idx = alreadyFilledCount; idx < jobs.length; idx++) {
      const job = jobs[idx];
      let panels = getPanels();
      if (panels.length <= idx) {
        const addBtn =
          section.querySelector('[data-automation-id="Add"], [data-automation-id="add-button"], button[aria-label*="Add Work Experience" i]') ||
          Array.from(section.querySelectorAll('button')).find((b) => /^\s*add(\s+another)?\s*$/i.test(JH.txt(b)));
        if (!addBtn) break;
        JH.mouseClick(addBtn);
        await JH.sleep(450);
        panels = getPanels();
      }

      const panel = panels[panels.length - 1] || section;
      const setInPanel = (daid, val, label) => {
        if (!val) return;
        const els = findAllByDaid(daid, panel);
        const el = els[els.length - 1];
        if (!el || !JH.isVisible(el)) return;
        JH.setTextValue(el, val);
        skipElements.add(el);
        const rec = {
          el,
          label: `Work[${idx + 1}] ${label}`,
          widget: el.tagName === 'TEXTAREA' ? 'textarea' : 'text',
          source: 'rule:workday',
          expected: val,
          status: 'filled',
          selector: `[data-automation-id="${daid}"]`,
        };
        trace.push(rec);
        filledRecords.push(rec);
      };

      setInPanel('jobTitle', job.title, 'Job Title');
      setInPanel('company', job.company, 'Company');
      setInPanel('location', job.location, 'Location');

      const curCb = findAllByDaid('currentlyWorkHere', panel).pop();
      if (curCb && JH.isVisible(curCb)) {
        skipElements.add(curCb);
        if (Boolean(curCb.checked) !== Boolean(job.currently_working)) {
          JH.mouseClick(curCb);
          if (Boolean(curCb.checked) !== Boolean(job.currently_working)) curCb.click();
        }
      }

      const startBox = findAllByDaid('formField-startDate', panel).pop();
      if (startBox) {
        await fillSegmentedDate(startBox, job.start_month, job.start_year);
        startBox.querySelectorAll('input').forEach((i) => skipElements.add(i));
      }
      if (!job.currently_working) {
        const endBox = findAllByDaid('formField-endDate', panel).pop();
        if (endBox) {
          await fillSegmentedDate(endBox, job.end_month, job.end_year);
          endBox.querySelectorAll('input').forEach((i) => skipElements.add(i));
        }
      }

      setInPanel('description', job.description, 'Role Description');
    }
  }

  async function fillRepeatingEducation(profile, trace, skipElements, filledRecords) {
    const section = findByDaid('educationSection');
    const schools = profile.education || [];
    if (!section || !schools.length) return;

    const existingFilled = section.querySelectorAll('[data-automation-id="school"], [data-automation-id="formField-school"] input');
    const alreadyHasSchool = Array.from(existingFilled).some((i) => i.value && i.value.trim());
    const alreadyChip = section.querySelector('[data-automation-id="formField-school"] [data-automation-id="selectedItem"]');
    if (alreadyHasSchool || alreadyChip) return;

    for (let idx = 0; idx < schools.length; idx++) {
      const edu = schools[idx];
      const getPanels = () => Array.from(section.querySelectorAll('[data-automation-id^="education-"]')).filter(JH.isVisible);
      let panels = getPanels();
      if (panels.length <= idx) {
        const addBtn =
          section.querySelector('[data-automation-id="Add"], [data-automation-id="add-button"], button[aria-label*="Add Education" i]') ||
          Array.from(section.querySelectorAll('button')).find((b) => /^\s*add(\s+another)?\s*$/i.test(JH.txt(b)));
        if (addBtn) {
          JH.mouseClick(addBtn);
          await JH.sleep(450);
          panels = getPanels();
        }
      }
      const panel = panels[panels.length - 1] || section;

      // School: can be either a plain text input (`[data-automation-id="school"]`) OR a searchable multiselect input
      const schoolText = findAllByDaid('school', panel).pop();
      const schoolSearch = panel.querySelector('[data-automation-id="formField-school"] input[data-automation-id="searchBox"], [data-automation-id="formField-schoolName"] input[data-automation-id="searchBox"]');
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
      const degreeBtn = findAllByDaid('degree', panel).pop();
      if (degreeBtn && JH.isVisible(degreeBtn)) {
        const res = await JH.setWorkdayPromptButton(
          degreeBtn,
          [edu.degree, edu.degree_level, "Bachelor's Degree", 'Bachelor of Science', 'BS'],
          'Degree'
        );
        skipElements.add(degreeBtn);
        trace.push({ label: 'Education Degree', widget: 'wdselect', source: 'rule:workday', status: res.ok ? 'filled' : 'failed', selected: res.selectedText, reason: res.reason });
      }

      // Field of Study searchable input
      const fosSearch = panel.querySelector('[data-automation-id="formField-fieldOfStudy"] input, [data-automation-id="fieldOfStudy"] input');
      if (fosSearch && JH.isVisible(fosSearch) && edu.field_of_study) {
        const res = await JH.setWorkdaySearchable(fosSearch, [edu.field_of_study], 'Field of Study');
        skipElements.add(fosSearch);
        trace.push({ label: 'Field of Study', widget: 'wdsearch', source: 'rule:workday', status: res.ok ? 'filled' : 'failed', selected: res.selectedText, reason: res.reason });
      }

      // GPA
      const gpaEl = findAllByDaid('gpa', panel).pop();
      if (gpaEl && JH.isVisible(gpaEl) && edu.gpa) {
        JH.setTextValue(gpaEl, edu.gpa);
        skipElements.add(gpaEl);
        const rec = { el: gpaEl, label: 'GPA', widget: 'text', source: 'rule:workday', expected: edu.gpa, status: 'filled' };
        trace.push(rec);
        filledRecords.push(rec);
      }

      // Dates (From / To Year)
      const firstYear = panel.querySelector('[data-automation-id="formField-firstYearAttended"]');
      if (firstYear && edu.start_year) {
        await fillSegmentedDate(firstYear, null, edu.start_year);
        firstYear.querySelectorAll('input').forEach((i) => skipElements.add(i));
      }
      const lastYear = panel.querySelector('[data-automation-id="formField-lastYearAttended"]');
      if (lastYear && edu.end_year) {
        await fillSegmentedDate(lastYear, null, edu.end_year);
        lastYear.querySelectorAll('input').forEach((i) => skipElements.add(i));
      }
    }
  }

  async function fillWorkdayPromptDropdowns(profile, answers, trace, skipElements, filledRecords) {
    // Handle all remaining Workday prompt dropdown buttons (`button[aria-haspopup="listbox"]`) on
    // Application Questions, Voluntary Disclosures, and Self-Identify steps!
    const buttons = Array.from(
      document.querySelectorAll('button[aria-haspopup="listbox"]')
    ).filter((b) => JH.isVisible(b) && !skipElements.has(b));

    for (const btn of buttons) {
      const curText = JH.txt(btn);
      if (curText && !/^(select one|select|choose)$/i.test(curText)) continue;

      const label = JH.getFieldLabel(btn);
      const info = JH.buildFieldInfo(btn, label);
      const resolved = JH.resolveValueForField(btn, info, profile, answers);
      if (!resolved) {
        trace.push({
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
    const section =
      findByDaid('skillsSection') ||
      findByDaid('formField-skills') ||
      document.querySelector('[data-automation-id*="skills" i]');
    if (!section || !JH.isVisible(section)) return null;
    const input = section.querySelector('input[data-automation-id="searchBox"], input[type="text"], input:not([type])');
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
      const res = await JH.setWorkdaySearchable(ctx.input, [skill], 'Skills');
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

    if (existing.size >= MAX_SKILLS_TO_FILL) return;

    const added = [];
    // Walk ordered pool (JD-matched skills first, then top defaults) until we reach MAX_SKILLS_TO_FILL (10)
    for (const skill of plan.allOrdered) {
      if (existing.size >= MAX_SKILLS_TO_FILL) break;
      const norm = JH.normalizeText(skill);
      if (existing.has(norm)) continue;
      lastSkillQueue.tried.add(norm);
      const res = await JH.setWorkdaySearchable(input, [skill], 'Skills');
      if (res.ok) {
        existing.add(JH.normalizeText(res.selectedText || skill));
        existing.add(norm);
        added.push(res.selectedText || skill);
      }
      await JH.sleep(100);
    }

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

    // Self-Identify signature name + today's date
    const sigName = findByDaid('name');
    if (sigName && sigName.tagName === 'INPUT' && JH.isVisible(sigName) && !sigName.value && P.full_name) {
      JH.setTextValue(sigName, P.full_name);
      skipElements.add(sigName);
      const rec = { el: sigName, label: 'Signature Name', widget: 'text', source: 'rule:workday', expected: P.full_name, status: 'filled' };
      trace.push(rec);
      filledRecords.push(rec);
    }

    const sigDate = findByDaid('dateSignedOn');
    if (sigDate) {
      const now = new Date();
      const monthEl = sigDate.querySelector('[data-automation-id="dateSectionMonth-input"]');
      const dayEl = sigDate.querySelector('[data-automation-id="dateSectionDay-input"]');
      const yearEl = sigDate.querySelector('[data-automation-id="dateSectionYear-input"]');
      if (monthEl && JH.isVisible(monthEl) && !monthEl.value) {
        JH.setTextValue(monthEl, String(now.getMonth() + 1).padStart(2, '0'));
        skipElements.add(monthEl);
      }
      if (dayEl && JH.isVisible(dayEl) && !dayEl.value) {
        JH.setTextValue(dayEl, String(now.getDate()).padStart(2, '0'));
        skipElements.add(dayEl);
      }
      if (yearEl && JH.isVisible(yearEl) && !yearEl.value) {
        JH.setTextValue(yearEl, String(now.getFullYear()));
        skipElements.add(yearEl);
      }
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
    await fillRepeatingWorkExperience(profile, trace, skipElements, filledRecords);
    await fillRepeatingEducation(profile, trace, skipElements, filledRecords);
    await fillWorkdaySkills(profile, ctx.jobContext, trace, skipElements);
    await fillWorkdaySelfIdentifyAndExtras(profile, trace, skipElements, filledRecords);
    await fillWorkdayPromptDropdowns(profile, answers, trace, skipElements, filledRecords);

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
