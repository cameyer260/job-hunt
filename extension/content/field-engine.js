// Core widget fill engine: React/MAIN-world text setter, native select, custom radio/checkbox,
// Ashby Yes/No button groups, ARIA/React-Select comboboxes, Workday prompt dropdowns & typeaheads,
// Resume PDF upload via DataTransfer, and 300ms post-fill read-back verification.
(() => {
  const JH = (window.JH = window.JH || {});

  const RESUME_INPUT_RE = /\b(resume|cv|curriculum vitae)\b/i;
  const NOT_RESUME_INPUT_RE = /\b(cover letter|transcript|portfolio|writing sample|autofill|auto-fill|parse|import)\b/i;

  function mouseClick(el) {
    if (!el) return;
    try {
      el.scrollIntoView({ block: 'nearest', behavior: 'instant' });
    } catch {
      /* ignore */
    }
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) {
      const Ctor = type.startsWith('pointer') && typeof PointerEvent === 'function' ? PointerEvent : MouseEvent;
      el.dispatchEvent(new Ctor(type, { bubbles: true, cancelable: true, view: window, button: 0 }));
    }
  }

  function highlightSuccess(el) {
    if (!el || !el.style) return;
    const prev = el.style.boxShadow;
    el.style.boxShadow = '0 0 0 2px #22c55e';
    setTimeout(() => {
      el.style.boxShadow = prev;
    }, 2200);
  }

  // Fallback isolated-world setter if MAIN-world bridge wasn't loaded (e.g., restricted frame)
  function setTextIsolated(el, value, opts = {}) {
    const strVal = String(value ?? '');
    const proto = el.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    el.focus({ preventScroll: true });
    if (setter) setter.call(el, strVal);
    else el.value = strVal;
    try {
      el.dispatchEvent(new InputEvent('input', { bubbles: true, data: strVal, inputType: 'insertText' }));
    } catch {
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }
    el.dispatchEvent(new Event('change', { bubbles: true }));
    if (!opts.noBlur) {
      el.dispatchEvent(new FocusEvent('blur', { bubbles: false }));
      el.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    }
  }

  function setTextValue(el, value, opts = {}) {
    const res = JH.bridgeCall(el, 'setVal', { value: String(value ?? ''), opts });
    if (!res.ok) {
      setTextIsolated(el, value, opts);
    }
    highlightSuccess(el);
    return {
      ok: true,
      hadReactProps: Boolean(res.hadReactProps),
      domValue: el.value,
    };
  }

  // Option matching across native <select>, ARIA comboboxes, and Workday promptOption lists
  function pickBestOption(options, candidateValues, label = '') {
    const candidates = Array.isArray(candidateValues) ? candidateValues : [candidateValues];
    const items = options
      .map((opt) => {
        const text = String(opt.text ?? opt.textContent ?? '').replace(/\s+/g, ' ').trim();
        const value = String(opt.value ?? text).trim();
        return {
          raw: opt,
          text,
          value,
          normText: JH.normalizeText(text),
          expanded: JH.expandPlaceWords(text),
        };
      })
      .filter((i) => i.normText && !/^(select one|select|choose|please select|--)$/.test(i.normText));

    if (!items.length) return null;

    for (const cand of candidates) {
      if (!cand) continue;
      const wantNorm = JH.normalizeText(cand);
      const wantExpanded = JH.expandPlaceWords(cand);
      const wantWords = wantExpanded.split(' ').filter(Boolean);
      if (!wantNorm) continue;

      // 1. Exact match (normalized or place-expanded)
      const exact = items.find((i) => i.normText === wantNorm || i.expanded === wantExpanded);
      if (exact) return exact.raw;

      // 2. Decline / Prefer not to say pattern
      const declineRe = /prefer not|decline|don t wish|do not wish|rather not|choose not/;
      if (declineRe.test(wantNorm)) {
        const dec = items.find((i) => declineRe.test(i.normText));
        if (dec) return dec.raw;
      }

      // 3. Explicit Yes/No list
      const allYesNo = items.every((i) =>
        /^(yes|no|i don t wish|prefer not|decline|not applicable)/.test(i.normText)
      );
      if (allYesNo) {
        const yn = JH.parseYesNo(cand);
        if (yn) {
          const hit = items.find((i) => new RegExp(`^${yn}\\b`).test(i.normText));
          if (hit) return hit.raw;
        }
      }

      // 4. Every wanted word present, preferring fewest extra words
      let bestAll = null;
      let bestExtra = Infinity;
      for (const item of items) {
        const words = item.expanded.split(' ').filter(Boolean);
        const padded = ` ${words.join(' ')} `;
        if (wantWords.every((w) => padded.includes(` ${w} `))) {
          const extra = words.length - wantWords.length;
          if (extra < bestExtra) {
            bestAll = item.raw;
            bestExtra = extra;
          }
        }
      }
      if (bestAll) return bestAll;

      // 5. Starts-with or clean substring match
      const starts = items.find((i) => i.normText.startsWith(wantNorm) || i.expanded.startsWith(wantExpanded));
      if (starts) return starts.raw;
      if (wantNorm.length >= 4) {
        const contains = items.find(
          (i) => i.normText.includes(wantNorm) || (i.normText.length >= 4 && wantNorm.includes(i.normText))
        );
        if (contains) return contains.raw;
      }

      // 6. Token overlap scoring for verbose EEO / sponsorship / veteran / disability statements
      if (wantWords.length >= 2) {
        let best = null;
        let bestScore = 0;
        const significant = wantWords.filter((w) => w.length >= 3);
        for (const item of items) {
          let score = 0;
          if (/not a.*veteran|no.*disability/.test(wantNorm) && /\bno\b|not a/.test(item.normText)) score += 3;
          if (/\bhispanic\b|\blatino\b/.test(wantNorm) && /\bhispanic\b|\blatino\b/.test(item.normText)) score += 5;
          for (const w of significant) {
            if (item.expanded.includes(w)) score += 1;
          }
          if (score > bestScore && score >= Math.min(2, significant.length)) {
            bestScore = score;
            best = item.raw;
          }
        }
        if (best) return best;
      }
    }

    // Special fallback: if asking about sponsorship/work auth on a Yes/No list
    if (/sponsor/i.test(label) && /\b(no|citizen)\b/i.test(String(candidates[0] || ''))) {
      const noOpt = items.find((i) => /^no\b/.test(i.normText));
      if (noOpt) return noOpt.raw;
    }
    return null;
  }

  function setNativeSelect(selectEl, candidates, label = '') {
    const opts = Array.from(selectEl.options).map((o) => ({
      text: o.text,
      value: o.value,
      el: o,
    }));
    const match = pickBestOption(opts, candidates, label);
    if (!match) return { ok: false, reason: 'no-matching-option' };

    const setter = Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value')?.set;
    if (setter) setter.call(selectEl, match.el.value);
    else selectEl.value = match.el.value;
    selectEl.dispatchEvent(new Event('input', { bubbles: true }));
    selectEl.dispatchEvent(new Event('change', { bubbles: true }));
    selectEl.dispatchEvent(new FocusEvent('blur', { bubbles: false }));
    highlightSuccess(selectEl);
    return { ok: true, selectedText: match.text };
  }

  function setRadioGroup(radios, candidates, label = '') {
    const opts = radios.map((r) => ({
      text: JH.getOptionLabel(r),
      value: r.value,
      el: r,
    }));
    const match = pickBestOption(opts, candidates, label);
    if (!match) return { ok: false, reason: 'no-matching-radio' };

    const target = match.el;
    const lbl = (target.id && document.querySelector(`label[for="${CSS.escape(target.id)}"]`)) || target.closest('label');
    if (lbl) mouseClick(lbl);
    if (!target.checked) {
      mouseClick(target);
      target.click();
    }
    highlightSuccess(lbl || target);
    return { ok: Boolean(target.checked), selectedText: match.text };
  }

  function setCheckboxGroup(checkboxes, candidates, label = '') {
    // Single checkbox (consent / confirmation / "I currently work here")
    if (checkboxes.length === 1) {
      const cb = checkboxes[0];
      const yn = JH.parseYesNo(Array.isArray(candidates) ? candidates[0] : candidates);
      if (yn === null) return { ok: false, reason: 'non-boolean-checkbox' };
      const wantChecked = yn === 'yes';
      if (cb.checked !== wantChecked) {
        const lbl = (cb.id && document.querySelector(`label[for="${CSS.escape(cb.id)}"]`)) || cb.closest('label');
        if (lbl) mouseClick(lbl);
        if (cb.checked !== wantChecked) cb.click();
      }
      highlightSuccess(cb);
      return { ok: cb.checked === wantChecked, selectedText: wantChecked ? 'Checked' : 'Unchecked' };
    }

    const opts = checkboxes.map((c) => ({
      text: JH.getOptionLabel(c),
      value: c.value,
      el: c,
    }));
    const match = pickBestOption(opts, candidates, label);
    if (!match) return { ok: false, reason: 'no-matching-checkbox' };
    const cb = match.el;
    if (!cb.checked) {
      const lbl = (cb.id && document.querySelector(`label[for="${CSS.escape(cb.id)}"]`)) || cb.closest('label');
      if (lbl) mouseClick(lbl);
      if (!cb.checked) cb.click();
    }
    highlightSuccess(cb);
    return { ok: Boolean(cb.checked), selectedText: match.text };
  }

  function setButtonGroup(buttons, candidates, label = '') {
    const opts = buttons
      .filter((b) => b.type === 'button' && !b.disabled)
      .map((b) => ({
        text: b.dataset?.option || JH.txt(b),
        value: b.dataset?.option || JH.txt(b),
        el: b,
      }));
    const match = pickBestOption(opts, candidates, label);
    if (!match) return { ok: false, reason: 'no-matching-button' };
    mouseClick(match.el);
    highlightSuccess(match.el);
    return { ok: true, selectedText: match.text };
  }

  // Open ARIA / React-Select combobox, match visible options or type-to-filter, then click match
  async function setCombobox(input, candidates, label = '') {
    const control = input.closest('[class*="__control"], [role="combobox"], .select2-container') || input.parentElement;
    const opener =
      control?.querySelector('[class*="__indicators"], [class*="__value-container"]') ||
      control ||
      input;
    input.focus({ preventScroll: true });
    mouseClick(opener);
    await JH.sleep(160);

    const getOptions = () => {
      const listIds = [input.getAttribute('aria-controls'), input.getAttribute('aria-owns')].filter(Boolean);
      const scoped = listIds.flatMap((id) =>
        Array.from(document.getElementById(id)?.querySelectorAll('[role="option"]') || [])
      );
      if (scoped.length) return scoped.filter(JH.isVisible);
      if (input.id) {
        const rs = Array.from(document.querySelectorAll(`[id^="react-select-${CSS.escape(input.id)}-option"]`));
        if (rs.length) return rs.filter(JH.isVisible);
      }
      return Array.from(
        document.querySelectorAll('[role="option"], [class*="select__option"], [data-automation-id="promptOption"]')
      ).filter((o) => JH.isVisible(o) && !o.closest('.iti'));
    };

    let options = getOptions();
    let match = options.length > 0 && options.length <= 20 ? pickBestOption(options, candidates, label) : null;

    if (!match) {
      const firstCand = String((Array.isArray(candidates) ? candidates[0] : candidates) || '').trim();
      const baseQuery = firstCand.split(',')[0].trim();
      const words = baseQuery.split(/\s+/).filter(Boolean);
      // Try full phrase first, then shorter prefixes/distinctive last word (handles e.g. "State University - Springfield")
      const queries = [baseQuery];
      if (words.length >= 3) queries.push(words.slice(0, 3).join(' '));
      if (words.length >= 2 && words[words.length - 1].length >= 6) queries.push(words[words.length - 1]);

      for (const query of queries) {
        if (!query) continue;
        setTextValue(input, query, { noBlur: true });
        const deadline = Date.now() + 2200;
        while (Date.now() < deadline) {
          await JH.sleep(200);
          options = getOptions();
          if (options.length) {
            match = pickBestOption(options, candidates, label);
            if (match) break;
          }
          if (document.querySelector('[class*="menu-notice--no-options"]')) break;
        }
        if (match) break;
      }
    }

    if (match) {
      mouseClick(match);
      await JH.sleep(140);
      highlightSuccess(control || input);
      return { ok: true, selectedText: JH.txt(match) };
    }

    // Close menu cleanly and leave no stray text
    setTextValue(input, '', { noBlur: true });
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    return { ok: false, reason: 'no-combobox-option' };
  }

  // Workday "Select One" prompt dropdown button -> [data-automation-id="promptOption"]
  async function setWorkdayPromptButton(button, candidates, label = '') {
    mouseClick(button);
    const deadline = Date.now() + 2500;
    let options = [];
    while (Date.now() < deadline) {
      await JH.sleep(140);
      options = Array.from(
        document.querySelectorAll('[data-automation-id="promptOption"], [role="option"]')
      ).filter(JH.isVisible);
      if (options.length) break;
    }
    const match = pickBestOption(options, candidates, label);
    if (match) {
      mouseClick(match);
      await JH.sleep(160);
      highlightSuccess(button);
      return { ok: true, selectedText: JH.txt(match) };
    }
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    return { ok: false, reason: 'no-wd-prompt-option', available: options.slice(0, 8).map(JH.txt) };
  }

  // Workday searchable typeahead (School, Field of Study, How Did You Hear nested prompt)
  async function setWorkdaySearchable(input, candidates, label = '') {
    const firstCand = String((Array.isArray(candidates) ? candidates[0] : candidates) || '').trim();
    if (!firstCand) return { ok: false, reason: 'empty-value' };

    input.scrollIntoView({ block: 'center', behavior: 'instant' });
    input.focus({ preventScroll: true });

    const getOpts = () =>
      Array.from(
        document.querySelectorAll(
          '[data-automation-id="promptOption"], [data-automation-id="menuItem"], [role="option"]'
        )
      ).filter(JH.isVisible);

    const waitOpts = async (timeoutMs = 1400) => {
      const end = Date.now() + timeoutMs;
      while (Date.now() < end) {
        await JH.sleep(140);
        const found = getOpts();
        if (found.length) return found;
      }
      return getOpts();
    };

    // Try Enter first (Workday standard search trigger), then Tab fallback if needed
    JH.bridgeCall(input, 'searchKey', { value: firstCand, key: 'Enter' });
    let options = await waitOpts(1200);
    if (!options.length) {
      JH.bridgeCall(input, 'searchKey', { value: firstCand, key: 'Tab' });
      options = await waitOpts(1200);
    }
    // Retry with first significant token if full string over-filtered
    if (!options.length) {
      const token = firstCand.split(/[\s,]+/).find((t) => t.length >= 4);
      if (token && token !== firstCand) {
        JH.bridgeCall(input, 'searchKey', { value: token, key: 'Enter' });
        options = await waitOpts(1200);
      }
    }

    const match = pickBestOption(options, candidates, label);
    if (match) {
      mouseClick(match);
      await JH.sleep(220);
      highlightSuccess(input);
      return { ok: true, selectedText: JH.txt(match) };
    }

    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    return { ok: false, reason: 'no-wd-search-option', available: options.slice(0, 6).map(JH.txt) };
  }

  // Resume PDF attachment via DataTransfer (decodes base64 locally so page CSP cannot block it)
  function base64ToFile(base64, filename, mimeType = 'application/pdf') {
    const binary = atob(base64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) {
      bytes[i] = binary.charCodeAt(i);
    }
    return new File([bytes], filename || 'resume.pdf', { type: mimeType });
  }

  function isResumeFileInput(input) {
    const daid = input.getAttribute('data-automation-id') || '';
    if (daid === 'file-upload-input-ref') {
      // On Workday, skip if inside "Autofill with Resume" start screen
      const pageHeading = JH.txt(document.querySelector('[data-automation-id="applyFlowPage"] h2, h1')).toLowerCase();
      if (/autofill with resume/.test(pageHeading)) return false;
      return true;
    }
    const text = [
      input.name,
      input.id,
      input.getAttribute('aria-label'),
      daid,
      JH.getFieldLabel(input),
      input.closest('.field, fieldset, .ashby-application-form-field-entry, [data-automation-id]')?.textContent?.slice(0, 140),
    ]
      .filter(Boolean)
      .join(' ')
      .replace(/[_-]+/g, ' ');
    return RESUME_INPUT_RE.test(text) && !NOT_RESUME_INPUT_RE.test(text);
  }

  async function attachResumeToPage(variantId) {
    const inputs = Array.from(document.querySelectorAll('input[type="file"]')).filter(
      (input) => !input.disabled && !(input.files && input.files.length) && isResumeFileInput(input)
    );
    if (!inputs.length) return { attached: 0, reason: 'no-resume-input' };

    const resume = await JH.hostCall('get_resume', { variant_id: variantId || '' });
    if (!resume?.data_base64) return { attached: 0, reason: 'no-resume-data' };

    const file = base64ToFile(resume.data_base64, resume.filename, resume.mime_type);
    let attached = 0;
    for (const input of inputs) {
      const dt = new DataTransfer();
      dt.items.add(file);
      input.files = dt.files;
      input.dispatchEvent(new Event('input', { bubbles: true }));
      input.dispatchEvent(new Event('change', { bubbles: true }));
      attached++;
    }
    return { attached, filename: file.name, variantId: resume.id, label: resume.label };
  }

  // Post-fill read-back verification (300ms settle) to catch controlled React inputs reverting values
  function valueMatches(actual, expected) {
    if (!expected) return true;
    const a = JH.normalizeText(actual);
    const e = JH.normalizeText(expected);
    if (!a) return false;
    return a === e || a.includes(e) || e.includes(a);
  }

  async function verifyFilledFields(records) {
    if (!records.length) return [];
    await JH.sleep(300);
    const failures = [];
    for (const rec of records) {
      const el = rec.el;
      if (!el || !el.isConnected) continue;

      if (rec.widget === 'text' || rec.widget === 'textarea') {
        const reactCheck = JH.bridgeCall(el, 'inspect');
        const domVal = el.value ?? '';
        const domOk = valueMatches(domVal, rec.expected);
        const reactOk =
          !reactCheck.hadReactProps ||
          reactCheck.reactValue === null ||
          valueMatches(reactCheck.reactValue, rec.expected);
        if (!domOk || !reactOk) {
          rec.status = 'failed_to_stick';
          rec.readback = { domVal, reactValue: reactCheck.reactValue };
          failures.push(rec);
        }
      } else if (rec.widget === 'select') {
        const chosenText = el.options?.[el.selectedIndex]?.text || '';
        if (!chosenText || /^(select|choose|--)/i.test(chosenText.trim())) {
          rec.status = 'failed_to_stick';
          rec.readback = { chosenText };
          failures.push(rec);
        }
      } else if (rec.widget === 'combobox' || rec.widget === 'wdselect' || rec.widget === 'wdsearch') {
        const container = el.closest('[class*="__control"], [data-automation-id]') || el.parentElement;
        const shown = `${el.value || ''} ${JH.txt(container || el)}`;
        if (!valueMatches(shown, rec.expected)) {
          rec.status = 'failed_to_stick';
          rec.readback = { shown: shown.slice(0, 100) };
          failures.push(rec);
        }
      }
    }
    return failures;
  }

  JH.mouseClick = mouseClick;
  JH.highlightSuccess = highlightSuccess;
  JH.setTextValue = setTextValue;
  JH.pickBestOption = pickBestOption;
  JH.setNativeSelect = setNativeSelect;
  JH.setRadioGroup = setRadioGroup;
  JH.setCheckboxGroup = setCheckboxGroup;
  JH.setButtonGroup = setButtonGroup;
  JH.setCombobox = setCombobox;
  JH.setWorkdayPromptButton = setWorkdayPromptButton;
  JH.setWorkdaySearchable = setWorkdaySearchable;
  JH.attachResumeToPage = attachResumeToPage;
  JH.verifyFilledFields = verifyFilledFields;
})();
