// Core widget fill engine: React/MAIN-world text setter, native select, custom radio/checkbox,
// Ashby Yes/No button groups, ARIA/React-Select comboboxes, Workday prompt dropdowns & typeaheads,
// Resume PDF upload via DataTransfer, and 300ms post-fill read-back verification.
(() => {
  const JH = (window.JH = window.JH || {});

  const RESUME_INPUT_RE = /\b(r[eé]sum[eé]|cv|curriculum\s+vitae)\b/i;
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

  function highlightSuccess(el, color = '#22c55e') {
    if (!el || !el.style) return;
    const prev = el.style.boxShadow;
    el.style.boxShadow = `0 0 0 2px ${color}`;
    setTimeout(() => {
      el.style.boxShadow = prev;
    }, 2800);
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
      .filter(
        (i) =>
          i.normText &&
          !/^(select one|select|choose|please select|--|search results(\s+\d+)?|loading|no items|no results)$/.test(
            i.normText
          )
      );

    if (!items.length) return null;

    const NEGATED_HISPANIC_RE = /\b(not|no|non|without)\s+(?:of\s+)?(?:hispanic|latino|latinx)\b/;
    const POS_HISPANIC_RE = /\b(?:hispanic|latino|latinx)\b/;
    const POS_VETERAN_RE =
      /\b(?:i\s+identify\s+as\s+(?:a\s+|one\s+or\s+more\b.*\b)?veterans?|i\s+am\s+a\s+(?:protected\s+|disabled\s+|military\s+)?veteran|yes\b.*\bveterans?|other\s+veteran|non\s+protected\s+veteran|veterans?\b.*\b(?:just|but)\s+not\b)\b/;
    const NEG_VETERAN_RE = /\b(?:not\s+a\s+(?:protected\s+)?veteran|non\s+veteran|no\b.*\bveteran)\b/;

    for (const cand of candidates) {
      if (!cand) continue;
      const wantNorm = JH.normalizeText(cand);
      const wantExpanded = JH.expandPlaceWords(cand);
      const wantWords = wantExpanded.split(' ').filter(Boolean);
      if (!wantNorm) continue;

      // Guard against negated EEO options ("Asian/No Hispanic Origin", "White (Not Hispanic or Latino)")
      // matching positive "Hispanic or Latino" candidates (and vice versa), and guard non-veteran
      // candidates against positive-veteran options like "I IDENTIFY AS A VETERAN, JUST NOT A PROTECTED VETERAN".
      const wantNegHispanic = NEGATED_HISPANIC_RE.test(wantNorm);
      const wantPosHispanic = POS_HISPANIC_RE.test(wantNorm) && !wantNegHispanic;
      const wantPosVeteran = POS_VETERAN_RE.test(wantNorm);
      const wantNotVeteran = NEG_VETERAN_RE.test(wantNorm) && !wantPosVeteran;
      const eligible = items.filter((item) => {
        const itemNeg = NEGATED_HISPANIC_RE.test(item.normText);
        if (wantPosHispanic && itemNeg) return false;
        if (wantNegHispanic && POS_HISPANIC_RE.test(item.normText) && !itemNeg) return false;
        const itemPosVet = POS_VETERAN_RE.test(item.normText);
        if (wantNotVeteran && itemPosVet) return false;
        if (wantPosVeteran && NEG_VETERAN_RE.test(item.normText) && !itemPosVet) return false;
        return true;
      });
      if (!eligible.length) continue;

      // 1. Exact match (normalized or place-expanded)
      const exact = eligible.find((i) => i.normText === wantNorm || i.expanded === wantExpanded);
      if (exact) return exact.raw;

      // 1b. Numeric range / bucket matching (e.g. GPA "3.57" -> "3.5 - 3.9", "3.5+", "Below 3.0")
      if (/^\d+(?:\.\d+)?$/.test(String(cand).trim())) {
        const numVal = parseFloat(cand);
        if (Number.isFinite(numVal)) {
          let bestRange = null;
          let bestSpan = Infinity;
          for (const item of eligible) {
            const rawText = String(item.raw?.text ?? item.raw?.textContent ?? '').trim();
            const rangeM = rawText.match(/\b(\d+(?:\.\d+)?)\s*(?:-|–|—|to)\s*(\d+(?:\.\d+)?)\b/i);
            if (rangeM) {
              const lo = parseFloat(rangeM[1]);
              const hiRaw = rangeM[2];
              const hi = parseFloat(hiRaw);
              const hiTol = /^\d+\.\d$/.test(hiRaw) ? hi + 0.0999 : hi;
              if (numVal >= lo && numVal <= hiTol) {
                const span = hiTol - lo;
                if (span < bestSpan) {
                  bestSpan = span;
                  bestRange = item.raw;
                }
              }
              continue;
            }
            const plusM = rawText.match(
              /(?:(?:>=|at\s+least|above|over|minimum(?:\s+of)?)\s*(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*(?:\+|or\s+(?:higher|above|greater)))/i
            );
            if (plusM) {
              const lo = parseFloat(plusM[1] || plusM[2]);
              if (numVal >= lo && 100 - lo < bestSpan) {
                bestSpan = 100 - lo;
                bestRange = item.raw;
              }
              continue;
            }
            const underM = rawText.match(/(?:<|below|under|less\s+than)\s*(\d+(?:\.\d+)?)/i);
            if (underM) {
              const hi = parseFloat(underM[1]);
              if (numVal < hi && 200 + hi < bestSpan) {
                bestSpan = 200 + hi;
                bestRange = item.raw;
              }
            }
          }
          if (bestRange) return bestRange;
        }
      }

      // 2. Decline / Prefer not to say pattern
      const declineRe = /prefer not|decline|don t wish|do not wish|rather not|choose not/;
      if (declineRe.test(wantNorm)) {
        const dec = eligible.find((i) => declineRe.test(i.normText));
        if (dec) return dec.raw;
      }

      // 3. Explicit Yes/No list
      const allYesNo = eligible.every((i) =>
        /^(yes|no|i don t wish|prefer not|decline|not applicable)/.test(i.normText)
      );
      if (allYesNo) {
        const yn = JH.parseYesNo(cand);
        if (yn) {
          const hit = eligible.find((i) => new RegExp(`^${yn}\\b`).test(i.normText));
          if (hit) return hit.raw;
        }
      }

      // 4. Every wanted word present, preferring fewest extra words and avoiding "referral" unless requested
      const wantReferral = /\breferr/.test(wantNorm);
      let bestAll = null;
      let bestPenalty = Infinity;
      for (const item of eligible) {
        const words = item.expanded.split(' ').filter(Boolean);
        const padded = ` ${words.join(' ')} `;
        if (wantWords.every((w) => padded.includes(` ${w} `))) {
          const extra = words.length - wantWords.length;
          const refPenalty = !wantReferral && /\breferr/.test(item.normText) ? 100 : 0;
          const penalty = extra + refPenalty;
          if (penalty < bestPenalty) {
            bestAll = item.raw;
            bestPenalty = penalty;
          }
        }
      }
      if (bestAll) return bestAll;

      // 5. Starts-with or clean substring match
      const starts = eligible.find((i) => i.normText.startsWith(wantNorm) || i.expanded.startsWith(wantExpanded));
      if (starts) return starts.raw;
      if (wantNorm.length >= 4) {
        const contains = eligible.find(
          (i) => i.normText.includes(wantNorm) || (i.normText.length >= 4 && wantNorm.includes(i.normText))
        );
        if (contains) return contains.raw;
      }

      // 6. Token overlap scoring for verbose EEO / sponsorship / veteran / disability statements
      // Skip loose overlap for school/university pickers so unknown schools fall through to "Other"
      // instead of selecting a completely wrong university that shares generic words like "University".
      const isSchoolField = /\b(school|university|college|institution)\b/i.test(label);
      if (wantWords.length >= 2 && !isSchoolField) {
        let best = null;
        let bestScore = 0;
        const significant = wantWords.filter((w) => w.length >= 3);
        for (const item of eligible) {
          const itemWordSet = new Set(item.expanded.split(' ').filter(Boolean));
          let score = 0;
          if (/not a.*veteran|no.*disability/.test(wantNorm) && /\bno\b|not a/.test(item.normText)) score += 3;
          if (wantPosHispanic && /\bhispanic\b|\blatino\b|\blatinx\b/.test(item.normText)) score += 5;
          for (const w of significant) {
            if (itemWordSet.has(w)) score += 1;
          }
          if (score > bestScore && score >= Math.min(2, significant.length)) {
            bestScore = score;
            best = item.raw;
          }
        }
        if (best) return best;
      }
    }

    // Special fallback: if asking about sponsorship/immigration support/work auth on a Yes/No list
    if (
      /sponsor|immigration\s+(support|assistance|sponsorship|petition)|visa/i.test(label) &&
      /\b(no|citizen)\b/i.test(String(candidates[0] || ''))
    ) {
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
    if (lbl) {
      mouseClick(lbl);
      if (!target.checked) lbl.click();
    }
    if (!target.checked) mouseClick(target);
    if (!target.checked) target.click();
    highlightSuccess(lbl || target);
    return { ok: Boolean(target.checked), selectedText: match.text };
  }

  function setCheckboxGroup(checkboxes, candidates, label = '') {
    // Single checkbox (consent / confirmation / "I currently work here")
    if (checkboxes.length === 1) {
      const cb = checkboxes[0];
      const candArr = Array.isArray(candidates) ? candidates : [candidates];
      const yn = candArr.map((c) => JH.parseYesNo(c)).find((v) => v !== null) ?? null;
      if (yn === null) return { ok: false, reason: 'non-boolean-checkbox' };
      const wantChecked = yn === 'yes';
      const lbl = (cb.id && document.querySelector(`label[for="${CSS.escape(cb.id)}"]`)) || cb.closest('label');
      if (cb.checked !== wantChecked) {
        if (lbl) {
          mouseClick(lbl);
          if (cb.checked !== wantChecked) lbl.click();
        }
        if (cb.checked !== wantChecked) cb.click();
      }
      highlightSuccess(lbl || cb);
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
      if (lbl) {
        mouseClick(lbl);
        if (!cb.checked) lbl.click();
      }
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
    JH.throwIfCancelled();
    const control = input.closest('[class*="__control"], [role="combobox"], .select2-container') || input.parentElement;
    const opener =
      control?.querySelector('[class*="__indicators"], [class*="__value-container"]') ||
      control ||
      input;
    input.focus({ preventScroll: true });
    mouseClick(opener);
    await JH.fillSleep(160);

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
      const candList = (Array.isArray(candidates) ? candidates : [candidates])
        .map((c) => String(c || '').trim())
        .filter(Boolean);
      const firstCand = candList[0] || '';
      const baseQuery = firstCand.split(',')[0].trim();
      const words = baseQuery.split(/\s+/).filter(Boolean);
      // Try full phrase first, then shorter prefixes/distinctive last word (handles e.g. "State University - Springfield"),
      // then explicit fallback candidates (e.g. "Other" when a target-school dropdown doesn't list the candidate's school)
      const queries = [];
      const addQ = (q) => {
        if (q && !queries.includes(q)) queries.push(q);
      };
      addQ(baseQuery);
      if (words.length >= 3) addQ(words.slice(0, 3).join(' '));
      if (words.length >= 2 && words[words.length - 1].length >= 6) addQ(words[words.length - 1]);
      for (const fallback of candList.slice(1, 4)) {
        addQ(/^other\b/i.test(fallback) ? 'Other' : fallback);
      }

      const primaryQueries = new Set([baseQuery, words.slice(0, 3).join(' '), words[words.length - 1]].filter(Boolean));
      for (const query of queries) {
        JH.throwIfCancelled();
        if (!query) continue;
        setTextValue(input, query, { noBlur: true });
        const deadline = Date.now() + 1800;
        while (Date.now() < deadline) {
          await JH.fillSleep(180);
          options = getOptions();
          if (options.length) {
            // Only fall back to secondary candidates ("Other") once we're actually querying fallback terms
            const activeCands = primaryQueries.has(query) ? [firstCand] : candList;
            match = pickBestOption(options, activeCands, label);
            if (match) break;
          }
          if (document.querySelector('[class*="menu-notice--no-options"]')) break;
        }
        if (match) break;
      }
    }

    if (match) {
      JH.throwIfCancelled();
      mouseClick(match);
      await JH.fillSleep(140);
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
    JH.throwIfCancelled();
    mouseClick(button);
    const deadline = Date.now() + 2500;
    let options = [];
    while (Date.now() < deadline) {
      await JH.fillSleep(140);
      options = Array.from(
        document.querySelectorAll('[data-automation-id="promptOption"], [role="option"]')
      ).filter(JH.isVisible);
      if (options.length) break;
    }
    JH.throwIfCancelled();
    const match = pickBestOption(options, candidates, label);
    if (match) {
      match.scrollIntoView({ block: 'nearest', behavior: 'instant' });
      mouseClick(match);
      await JH.fillSleep(160);
      // If Workday's scroll container swallowed the first click on a long dropdown, retry native click
      if (/^(select one|select|choose|--)$/i.test(JH.txt(button)) && match.isConnected && JH.isVisible(match)) {
        match.click();
        await JH.fillSleep(140);
      }
      highlightSuccess(button);
      return { ok: true, selectedText: JH.txt(match) };
    }
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await JH.fillSleep(100);
    // Ensure a failed dropdown is closed so its promptOptions cannot leak into the next dropdown
    if (Array.from(document.querySelectorAll('[data-automation-id="promptOption"], [role="option"]')).some(JH.isVisible)) {
      mouseClick(button);
      await JH.fillSleep(120);
    }
    return { ok: false, reason: 'no-wd-prompt-option', available: options.slice(0, 20).map(JH.txt) };
  }

  // Briefly open a Workday prompt dropdown to read its available option labels, then close it
  async function peekWorkdayPromptOptions(button) {
    JH.throwIfCancelled();
    mouseClick(button);
    const deadline = Date.now() + 1400;
    let options = [];
    while (Date.now() < deadline) {
      await JH.fillSleep(120);
      options = Array.from(
        document.querySelectorAll('[data-automation-id="promptOption"], [role="option"]')
      ).filter(JH.isVisible);
      if (options.length) break;
    }
    const labels = options
      .map(JH.txt)
      .filter((t) => t && !/^(select one|select|choose|--)$/i.test(t))
      .slice(0, 30);
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await JH.fillSleep(90);
    if (Array.from(document.querySelectorAll('[data-automation-id="promptOption"], [role="option"]')).some(JH.isVisible)) {
      mouseClick(button);
      await JH.fillSleep(100);
    }
    return labels;
  }

  const SKILL_TECH_QUALIFIER_WORDS =
    /\b(programming|language|software|framework|library|database|dbms|tool|system|version\s+control|cloud|platform|runtime|compiler|web|mobile|container\w*|cdn|sdk|api|markup|query|network\w*|operating|server|devops|testing|automation|scripting|computing|analytics|engine|protocol|service|architecture|ml|ai)\b/i;

  const SKILL_SUFFIX_WORDS =
    /^(programming|programming\s+language|language|software|framework|library|database|operating\s+system|system|platform|containers?|testing|development|engine|service|cloud|cli|api|sdk)$/i;

  const SKILL_EXACT_ALIASES = {
    'c++': ['c++', 'c/c++', 'cpp'],
    'c#': ['c#', 'csharp'],
    sql: ['sql', 'structured query language'],
    postgres: ['postgresql', 'postgres'],
    postgresql: ['postgresql', 'postgres'],
    express: ['express.js', 'expressjs', 'express'],
    nestjs: ['nestjs', 'nest.js'],
    'node.js': ['node.js', 'nodejs', 'node js'],
    'next.js': ['next.js', 'nextjs', 'next js'],
    'html/css': ['html/css', 'css/html', 'html5', 'html', 'css'],
    'linux/unix': ['linux/unix', 'unix/linux', 'linux', 'unix'],
    'ci/cd': ['ci/cd', 'continuous integration and continuous delivery', 'continuous integration/continuous delivery', 'continuous integration'],
    rag: ['retrieval-augmented generation', 'retrieval augmented generation', 'rag'],
  };

  function normSkillToken(s) {
    // Preserve +, #, ., / so "C++" never collapses to "C" (matching e.g. "C NMR")
    return String(s || '')
      .toLowerCase()
      .replace(/[^a-z0-9+#./\s-]+/g, ' ')
      .replace(/\s+/g, ' ')
      .trim();
  }

  function pickBestSkillOption(options, candidateValues) {
    const candidates = Array.isArray(candidateValues) ? candidateValues : [candidateValues];
    const items = options
      .map((opt) => {
        const text = String(opt.text ?? opt.textContent ?? '').replace(/\s+/g, ' ').trim();
        const parenMatch = text.match(/^(.+?)\s*\(([^)]+)\)\s*$/);
        const normFull = normSkillToken(text);
        const baseNorm = parenMatch ? normSkillToken(parenMatch[1]) : normFull;
        const qualifier = parenMatch ? parenMatch[2].trim() : '';
        const qualNorm = normSkillToken(qualifier);
        const slashParts = baseNorm.includes('/') ? baseNorm.split('/').map((p) => p.trim()).filter(Boolean) : [];
        return { raw: opt, text, normFull, baseNorm, qualifier, qualNorm, slashParts };
      })
      .filter((i) => i.normFull);

    if (!items.length) return null;

    for (const cand of candidates) {
      const want = normSkillToken(cand);
      if (!want) continue;
      const aliases = SKILL_EXACT_ALIASES[want] || [want];

      // Evaluate all visible options and pick the highest-confidence tier (never "Dart Guns", "C NMR", "Python IDLE", "U-SQL")
      let best = null;
      let bestTier = Infinity;

      for (const item of items) {
        let tier = Infinity;

        // Tier 1: Exact full match ("TypeScript", "C++", "Node.js", "PostgreSQL", "Docker", "Express.js")
        if (aliases.includes(item.normFull)) {
          tier = 1;
        }
        // Tier 2: Base matches skill/alias + parenthetical contains any tech qualifier
        // e.g. "Git (Version Control System)", "Flutter (Software Framework)", "C++ (Computer Programming Language)"
        else if (item.qualifier && aliases.includes(item.baseNorm) && SKILL_TECH_QUALIFIER_WORDS.test(item.qualifier)) {
          tier = 2;
        }
        // Tier 3a: Acronym in parentheses matches alias, e.g. "Structured Query Language (SQL)", "Retrieval-Augmented Generation (RAG)"
        else if (item.qualNorm && aliases.includes(item.qualNorm) && item.baseNorm.length >= 6) {
          tier = 3;
        }
        // Tier 3b: Skill/alias followed ONLY by a clean tech suffix word (no parens)
        // e.g. "C++ Programming", "C++ Programming Language", "Linux Operating System", "Docker Containers"
        else {
          for (const a of aliases) {
            if (item.baseNorm.startsWith(`${a} `)) {
              const suffix = item.baseNorm.slice(a.length + 1).trim();
              if (SKILL_SUFFIX_WORDS.test(suffix)) {
                tier = 3;
                break;
              }
            }
          }
        }
        // Tier 4: Slash-pair exact component, e.g. "C/C++" for "C++", "Linux/Unix" for "Linux/Unix"
        if (tier === Infinity && item.slashParts.length >= 2) {
          if (item.slashParts.some((p) => aliases.includes(p))) {
            tier = 4;
          }
        }
        // Tier 5: Multi-word phrase exact/base match (e.g. "Context Engineering")
        if (tier === Infinity && want.length >= 8 && want.includes(' ') && (item.normFull === want || item.baseNorm === want)) {
          tier = 5;
        }

        if (tier < bestTier) {
          bestTier = tier;
          best = item.raw;
          if (bestTier === 1) break;
        }
      }
      if (best) return best;
    }
    return null;
  }

  // Workday searchable typeahead (School, Field of Study, Skills, How Did You Hear nested prompt)
  async function setWorkdaySearchable(input, candidates, label = '', opts = {}) {
    JH.throwIfCancelled();
    const candList = (Array.isArray(candidates) ? candidates : [candidates])
      .map((c) => String(c || '').trim())
      .filter(Boolean);
    if (!candList.length) return { ok: false, reason: 'empty-value' };

    const matcherFn = opts.strictSkill
      ? (list) => pickBestSkillOption(list, candList)
      : (list) => pickBestOption(list, candList, label);

    const multiContainer = input.closest('[data-automation-id="multiSelectContainer"]');
    const countSelectedChips = () =>
      multiContainer ? multiContainer.querySelectorAll('[data-automation-id="selectedItem"]').length : 0;
    const initialChips = countSelectedChips();

    // If a previous searchable popup (e.g. Field of Study) is still open, dismiss it first
    const openPopup = document.querySelector('[data-automation-id="activeListContainer"], [data-automation-id="promptPopup"]');
    if (openPopup && JH.isVisible(openPopup) && !multiContainer?.contains(openPopup)) {
      document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await JH.fillSleep(150);
    }

    input.scrollIntoView({ block: 'center', behavior: 'instant' });
    input.focus({ preventScroll: true });

    const NON_OPT_RE = /^(search results(\s*\(\d+\))?|loading\.{0,3}|no items\.?|no results\.?)$/i;
    const filterValidOpts = (nodes) => {
      const seen = new Set();
      return nodes.filter((el) => {
        if (!el || seen.has(el) || !JH.isVisible(el)) return false;
        if (el.closest('header, nav, [role="navigation"]')) return false;
        const text = JH.txt(el);
        if (!text || NON_OPT_RE.test(text)) return false;
        seen.add(el);
        return true;
      });
    };

    const getOpts = () => {
      // Prefer options inside an active Workday popup/listbox container so page nav menuItems never pollute results
      const popupContainers = Array.from(
        document.querySelectorAll(
          '[data-automation-id="activeListContainer"], [data-automation-id="promptPopup"], [role="listbox"]'
        )
      ).filter(JH.isVisible);
      if (popupContainers.length) {
        const scoped = popupContainers.flatMap((c) =>
          Array.from(
            c.querySelectorAll(
              '[data-automation-id="promptOption"], [data-automation-id="promptLeafNode"], [role="option"], [data-automation-id="menuItem"]'
            )
          )
        );
        // If inner promptOption elements exist, prefer them over outer menuItem wrappers
        const inner = filterValidOpts(
          scoped.filter((el) => el.getAttribute('data-automation-id') !== 'menuItem' || !el.querySelector('[data-automation-id="promptOption"]'))
        );
        if (inner.length) return inner;
      }

      const direct = filterValidOpts(
        Array.from(
          document.querySelectorAll(
            '[data-automation-id="promptOption"], [data-automation-id="promptLeafNode"], [role="option"]'
          )
        )
      );
      if (direct.length) return direct;

      return filterValidOpts(
        Array.from(document.querySelectorAll('[data-automation-id="menuItem"]'))
      );
    };

    const hasNoItemsNotice = () =>
      Array.from(document.querySelectorAll('[data-automation-id="noItems"], [data-automation-id="activeListContainer"]')).some(
        (el) => JH.isVisible(el) && /\bno\s+(items|results)\b/i.test(JH.txt(el))
      );

    // Wait until a MATCHING option appears (not just any initial category/loading item!) or timeout
    const waitForMatch = async (timeoutMs = 2000) => {
      const start = Date.now();
      const end = start + timeoutMs;
      let latestOpts = [];
      while (Date.now() < end) {
        await JH.fillSleep(140);
        latestOpts = getOpts();
        if (latestOpts.length) {
          const hit = matcherFn(latestOpts);
          if (hit) return { match: hit, options: latestOpts };
        }
        if (Date.now() - start >= 450 && !latestOpts.length && hasNoItemsNotice()) {
          break;
        }
      }
      latestOpts = getOpts();
      return { match: matcherFn(latestOpts), options: latestOpts };
    };

    // Build up to 3 search queries (primary + fallback candidates or first distinctive token)
    const queries = [];
    const pushQuery = (q) => {
      const t = String(q || '').trim();
      if (t && !queries.includes(t)) queries.push(t);
    };
    pushQuery(candList[0]);
    if (!opts.strictSkill) {
      const firstToken = candList[0].split(/[\s,]+/).find((t) => t.length >= 4);
      if (firstToken && firstToken !== candList[0]) pushQuery(firstToken);
    }
    for (const c of candList.slice(1)) {
      if (queries.length >= 3) break;
      pushQuery(c);
    }

    let match = null;
    let lastOptions = [];

    for (let qi = 0; qi < queries.length; qi++) {
      JH.throwIfCancelled();
      const q = queries[qi];
      // Allow up to 3s for slow Workday REMOTE_SKILL XHRs (returns immediately once a match arrives or "No Items" appears)
      const timeoutMs = opts.strictSkill ? 3000 : candList.length === 1 ? (initialChips === 0 ? 2200 : 1500) : 2000;
      JH.bridgeCall(input, 'searchKey', { value: q, key: 'Enter' });
      let res = await waitForMatch(timeoutMs);
      if (res.match) {
        match = res.match;
        lastOptions = res.options;
        break;
      }
      lastOptions = res.options;

      // Only try Tab fallback if Enter yielded zero options AND no popup is open (on WD115 Tab closes open popups)
      const anyPopupOpen = Boolean(
        document.querySelector('[data-automation-id="activeListContainer"], [data-automation-id="promptPopup"]') &&
        JH.isVisible(document.querySelector('[data-automation-id="activeListContainer"], [data-automation-id="promptPopup"]'))
      );
      if (!lastOptions.length && !anyPopupOpen && qi === 0) {
        JH.bridgeCall(input, 'searchKey', { value: q, key: 'Tab' });
        res = await waitForMatch(900);
        if (res.match) {
          match = res.match;
          lastOptions = res.options;
          break;
        }
        lastOptions = res.options;
      }
    }

    if (match) {
      const selectedText = JH.txt(match);
      const row = match.closest('[data-automation-id="promptLeafNode"], [data-automation-id="menuItem"], [role="option"]');
      const nativeToggle = row?.querySelector('input[type="checkbox"], input[type="radio"]');
      const panelToggle = row?.querySelector('[data-automation-id="checkboxPanel"], [data-automation-id="radioBtn"]');

      // Click the primary target ONCE (never double-click a div toggle and accidentally uncheck it!)
      JH.throwIfCancelled();
      if (nativeToggle) {
        mouseClick(nativeToggle);
        if (!nativeToggle.checked) nativeToggle.click();
      } else if (panelToggle) {
        mouseClick(panelToggle);
      } else {
        mouseClick(match);
      }
      await JH.fillSleep(220);

      // Fallback only if chip count did NOT increase AND native toggle isn't checked
      const chipAdded = () => !multiContainer || countSelectedChips() > initialChips;
      if (!chipAdded() && !nativeToggle?.checked && match.isConnected && JH.isVisible(match)) {
        mouseClick(match);
        await JH.fillSleep(180);
      }
      if (!chipAdded() && !nativeToggle?.checked && row && row !== match && row.isConnected && JH.isVisible(row)) {
        mouseClick(row);
        await JH.fillSleep(180);
      }

      // If caller requires a confirmed chip (e.g. Workday Skills), verify the chip count actually increased
      if (opts.requireChip && multiContainer && countSelectedChips() <= initialChips) {
        setTextValue(input, '', { noBlur: true });
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        return { ok: false, reason: 'chip-not-added', selectedText };
      }

      highlightSuccess(multiContainer || input);
      return { ok: true, selectedText };
    }

    if (opts.strictSkill) {
      setTextValue(input, '', { noBlur: true });
    }
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    return { ok: false, reason: 'no-wd-search-option', available: lastOptions.slice(0, 6).map(JH.txt) };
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
    JH.throwIfCancelled();
    const inputs = Array.from(document.querySelectorAll('input[type="file"]')).filter(
      (input) => !input.disabled && !(input.files && input.files.length) && isResumeFileInput(input)
    );
    if (!inputs.length) return { attached: 0, reason: 'no-resume-input' };

    const resume = await JH.hostCall(
      'get_resume',
      { variant_id: variantId || '' },
      { signal: JH.getActiveFillSignal() }
    );
    JH.throwIfCancelled();
    if (!resume?.data_base64) return { attached: 0, reason: 'no-resume-data' };

    const file = base64ToFile(resume.data_base64, resume.filename, resume.mime_type);
    let attached = 0;
    for (const input of inputs) {
      JH.throwIfCancelled();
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
    if (a === e || a.includes(e) || e.includes(a)) return true;
    // Allow formatted numeric/currency/phone values (e.g. "$90,000" stripped by Workday to "90000" or "90000.00")
    if (!/[a-z]/i.test(String(actual)) && !/[a-z]/i.test(String(expected))) {
      const aDigits = String(actual).replace(/[^0-9.]/g, '');
      const eDigits = String(expected).replace(/[^0-9.]/g, '');
      if (aDigits && eDigits) {
        if (aDigits === eDigits) return true;
        const aNum = Number(aDigits);
        const eNum = Number(eDigits);
        if (Number.isFinite(aNum) && Number.isFinite(eNum) && aNum === eNum) return true;
      }
    }
    return false;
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
  JH.pickBestSkillOption = pickBestSkillOption;
  JH.setNativeSelect = setNativeSelect;
  JH.setRadioGroup = setRadioGroup;
  JH.setCheckboxGroup = setCheckboxGroup;
  JH.setButtonGroup = setButtonGroup;
  JH.setCombobox = setCombobox;
  JH.setWorkdayPromptButton = setWorkdayPromptButton;
  JH.peekWorkdayPromptOptions = peekWorkdayPromptOptions;
  JH.setWorkdaySearchable = setWorkdaySearchable;
  JH.attachResumeToPage = attachResumeToPage;
  JH.verifyFilledFields = verifyFilledFields;
})();
