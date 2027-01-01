// Generic ATS adapter — handles standard HTML/React forms, iCIMS (inside iframes),
// Workable, SmartRecruiters, BambooHR, Jobvite, and custom company portals.
(() => {
  const JH = (window.JH = window.JH || {});
  JH.adapters = JH.adapters || {};

  function resolveValueForField(el, info, profile, answers, widgetKind = 'text', jobContext = null) {
    const semanticKey = JH.mapSemanticKey(info);
    if (semanticKey) {
      if (
        (widgetKind === 'radio' || widgetKind === 'checkbox' || widgetKind === 'yesno' || widgetKind === 'wdselect' || widgetKind === 'select') &&
        JH.TEXT_ONLY_KEYS?.has(semanticKey)
      ) {
        return null;
      }
      const val = JH.resolveSemanticValue(semanticKey, profile, jobContext, info);
      if (val !== null && val !== '') {
        return {
          source: 'rule',
          semanticKey,
          value: String(val),
          candidates: JH.resolveCandidateValues(semanticKey, val, profile),
        };
      }
    }
    const mem = JH.lookupAnswerMemory(info.rawLabel, answers);
    if (mem) {
      return {
        source: 'memory',
        semanticKey: `memory:${mem.key}`,
        value: mem.value,
        candidates: [mem.value],
      };
    }
    return null;
  }

  function isComboboxInput(el) {
    if (el.tagName !== 'INPUT') return false;
    if (el.closest('.iti')) return false; // intl-tel-input country code picker manages itself
    return (
      el.getAttribute('role') === 'combobox' ||
      el.getAttribute('aria-autocomplete') === 'list' ||
      Boolean(el.closest('[class*="__control"], .select2-container'))
    );
  }

  async function fillGenericForm(ctx) {
    const { profile, answers, resumeVariantId, root = document, skipElements = new Set(), trace } = ctx;
    const seenRadios = new Set();
    const seenCheckboxGroups = new Set();
    const filledRecords = [];

    // 1. Native inputs, textareas, selects, and ARIA comboboxes
    const controls = Array.from(
      root.querySelectorAll('input, textarea, select')
    ).filter((el) => {
      if (skipElements.has(el)) return false;
      if (el.disabled || el.readOnly) return false;
      if (['hidden', 'submit', 'button', 'reset', 'image', 'file'].includes(el.type)) return false;
      if (JH.isSearchControl?.(el)) return false;
      // Never plain-text-fill Workday multiselect search inputs or touch option checkboxes inside open popups
      if (
        el.tagName === 'INPUT' &&
        (el.getAttribute('data-automation-id') === 'searchBox' ||
          el.getAttribute('data-automation-id') === 'checkboxPanel' ||
          el.getAttribute('data-uxi-widget-type') === 'selectinput' ||
          el.closest('[data-automation-id="multiSelectContainer"], [data-automation-id="activeListContainer"], [data-automation-id="promptPopup"], [role="listbox"]'))
      ) {
        return false;
      }
      return JH.isVisible(el);
    });

    for (const el of controls) {
      JH.throwIfCancelled();
      if (el.type === 'radio') {
        const groupBox = el.name ? null : JH.getChoiceGroup?.(el);
        const groupKey = el.name || groupBox || JH.getRadioGroupQuestion(el) || el.id;
        if (seenRadios.has(groupKey)) continue;
        seenRadios.add(groupKey);
        const radios = el.name
          ? Array.from(root.querySelectorAll(`input[type="radio"][name="${CSS.escape(el.name)}"]`)).filter(JH.isVisible)
          : groupBox
            ? Array.from(groupBox.querySelectorAll('input[type="radio"]')).filter(JH.isVisible)
            : [el];
        if (radios.some((r) => r.checked)) continue;
        const info = JH.buildFieldInfo(el);
        const resolved = resolveValueForField(el, info, profile, answers, 'radio');
        if (!resolved) {
          trace.push({ el, radios, label: info.rawLabel, widget: 'radio', status: 'skipped_unknown', selector: JH.describeElementSelector(el) });
          continue;
        }
        const res = JH.setRadioGroup(radios, resolved.candidates, info.rawLabel);
        trace.push({
          label: info.rawLabel,
          widget: 'radio',
          semanticKey: resolved.semanticKey,
          source: resolved.source,
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          selected: res.selectedText,
          selector: JH.describeElementSelector(el),
        });
        continue;
      }

      if (el.type === 'checkbox') {
        const groupBox = JH.getChoiceGroup?.(el);
        const groupKey = groupBox || el.id || el.name || el;
        if (seenCheckboxGroups.has(groupKey)) continue;
        seenCheckboxGroups.add(groupKey);
        const cbs = groupBox
          ? Array.from(groupBox.querySelectorAll('input[type="checkbox"]')).filter(JH.isVisible)
          : [el];
        if (cbs.some((c) => c.checked)) continue;
        const info = JH.buildFieldInfo(el);
        const resolved = resolveValueForField(el, info, profile, answers, 'checkbox');
        if (!resolved) {
          trace.push({ el, cbs, label: info.rawLabel, widget: 'checkbox', status: 'skipped_unknown', selector: JH.describeElementSelector(el) });
          continue;
        }
        const res = JH.setCheckboxGroup(cbs, resolved.candidates, info.rawLabel);
        trace.push({
          label: info.rawLabel,
          widget: 'checkbox',
          semanticKey: resolved.semanticKey,
          source: resolved.source,
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          selected: res.selectedText,
          selector: JH.describeElementSelector(el),
        });
        continue;
      }

      if (el.tagName === 'SELECT') {
        const currentText = el.options?.[el.selectedIndex]?.text || '';
        if (el.value && !/^(select|choose|please|--|\s*$)/i.test(currentText.trim())) continue;
        const info = JH.buildFieldInfo(el);
        const resolved = resolveValueForField(el, info, profile, answers);
        if (!resolved) {
          trace.push({ el, label: info.rawLabel, widget: 'select', status: 'skipped_unknown', selector: JH.describeElementSelector(el) });
          continue;
        }
        const res = JH.setNativeSelect(el, resolved.candidates, info.rawLabel);
        const rec = {
          el,
          label: info.rawLabel,
          widget: 'select',
          semanticKey: resolved.semanticKey,
          source: resolved.source,
          expected: res.selectedText || resolved.value,
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          selector: JH.describeElementSelector(el),
        };
        trace.push(rec);
        if (res.ok) filledRecords.push(rec);
        continue;
      }

      if (isComboboxInput(el)) {
        const ctrl = el.closest('[class*="__control"]');
        const already = ctrl?.querySelector('[class*="single-value"], [class*="multi-value__label"]')?.textContent?.trim();
        if (already) continue;
        const info = JH.buildFieldInfo(el);
        const resolved = resolveValueForField(el, info, profile, answers);
        if (!resolved) {
          trace.push({ el, label: info.rawLabel, widget: 'combobox', status: 'skipped_unknown', selector: JH.describeElementSelector(el) });
          continue;
        }
        const res = await JH.setCombobox(el, resolved.candidates, info.rawLabel);
        const rec = {
          el,
          label: info.rawLabel,
          widget: 'combobox',
          semanticKey: resolved.semanticKey,
          source: resolved.source,
          expected: res.selectedText || resolved.value,
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          selector: JH.describeElementSelector(el),
        };
        trace.push(rec);
        if (res.ok) filledRecords.push(rec);
        continue;
      }

      // Standard text / email / tel / url / number / textarea
      if (el.value && el.value.trim().length > 0) continue;
      const info = JH.buildFieldInfo(el);
      // Long-form textareas are open-ended essay prompts: only fill from Answer Memory
      // (plus explicit short factual prompts like "What is your major or field of study?")
      const resolved =
        el.tagName === 'TEXTAREA'
          ? (() => {
              const mem = JH.lookupAnswerMemory(info.rawLabel, answers);
              if (mem) {
                return { source: 'memory', semanticKey: `memory:${mem.key}`, value: mem.value, candidates: [mem.value] };
              }
              if (
                /\b(major|field\s+of\s+study)\b/i.test(info.rawLabel) &&
                !/\b(why|describe|explain|tell\s+us|project|experience|challenge)\b/i.test(info.rawLabel)
              ) {
                const fos = JH.resolveSemanticValue('education.field_of_study', profile, ctx.jobContext || null, info);
                if (fos) return { source: 'rule', semanticKey: 'education.field_of_study', value: String(fos), candidates: [String(fos)] };
              }
              return null;
            })()
          : resolveValueForField(el, info, profile, answers, 'text', ctx.jobContext || null);
      if (!resolved) {
        trace.push({
          el,
          label: info.rawLabel,
          widget: el.tagName === 'TEXTAREA' ? 'textarea' : 'text',
          status: 'skipped_unknown',
          selector: JH.describeElementSelector(el),
        });
        continue;
      }
      let finalValue = resolved.value;
      if (el.type === 'number' && resolved.semanticKey === 'defaults.desired_salary') {
        const m = String(finalValue).match(/\d[\d,]*(?:\.\d+)?/);
        if (m) finalValue = m[0].replace(/,/g, '');
      }
      if (resolved.semanticKey === 'personal.phone') {
        const hintText = [
          el.placeholder,
          el.getAttribute('aria-label'),
          el.closest('div, fieldset, .field')?.textContent?.slice(0, 180),
        ]
          .filter(Boolean)
          .join(' ')
          .toLowerCase();
        if (/without\s+(spaces|dashes|hyphens)|no\s+(spaces|dashes|hyphens)|digits\s+only|numbers\s+only/.test(hintText)) {
          let digits = String(finalValue).replace(/\D+/g, '');
          if (digits.length === 11 && digits.startsWith('1')) digits = digits.slice(1);
          if (digits.length >= 7) finalValue = digits;
        }
      }
      JH.setTextValue(el, finalValue);
      const rec = {
        el,
        label: info.rawLabel,
        widget: el.tagName === 'TEXTAREA' ? 'textarea' : 'text',
        semanticKey: resolved.semanticKey,
        source: resolved.source,
        expected: finalValue,
        status: 'filled',
        selector: JH.describeElementSelector(el),
      };
      trace.push(rec);
      filledRecords.push(rec);
    }

    // 2. Resume PDF upload (unless caller already attached it)
    JH.throwIfCancelled();
    if (!ctx.skipResume) {
      try {
        const res = await JH.attachResumeToPage(resumeVariantId);
        if (res.attached > 0) {
          trace.push({
            label: 'Resume Upload',
            widget: 'file',
            source: 'profile',
            status: 'filled',
            selected: `${res.filename} (${res.label || res.variantId})`,
          });
        }
      } catch (err) {
        if (err?.isFillCancelled) throw err;
        trace.push({
          label: 'Resume Upload',
          widget: 'file',
          status: 'error',
          reason: String(err?.message || err),
        });
      }
    }

    return filledRecords;
  }

  JH.adapters.Generic = {
    name: 'Generic',
    fill: fillGenericForm,
  };
  JH.adapters.iCIMS = {
    name: 'iCIMS',
    fill: fillGenericForm,
  };
  JH.resolveValueForField = resolveValueForField;
})();
