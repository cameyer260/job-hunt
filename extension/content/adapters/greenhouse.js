// Greenhouse adapter — supports both classic (`boards.greenhouse.io`) and new React
// (`job-boards.greenhouse.io`) forms including React-Select dropdowns, location search,
// education/EEO sections, and resume PDF upload.
(() => {
  const JH = (window.JH = window.JH || {});
  JH.adapters = JH.adapters || {};

  async function fillGreenhouse(ctx) {
    const { profile, trace } = ctx;
    const skipElements = new Set();
    const filledRecords = [];
    const P = profile.personal || {};

    // Explicit fast-path for canonical Greenhouse IDs before generic sweep
    const directMap = [
      ['#first_name', P.first_name, 'personal.first_name'],
      ['#last_name', P.last_name, 'personal.last_name'],
      ['#preferred_name', P.preferred_name, 'personal.preferred_name'],
      ['#email', P.email, 'personal.email'],
      ['#phone', P.phone, 'personal.phone'],
    ];

    for (const [sel, val, key] of directMap) {
      JH.throwIfCancelled();
      if (!val) continue;
      const el = document.querySelector(sel);
      if (!el || !JH.isVisible(el) || (el.value && el.value.trim())) continue;
      JH.setTextValue(el, val);
      skipElements.add(el);
      const rec = {
        el,
        label: JH.getFieldLabel(el) || sel,
        widget: 'text',
        semanticKey: key,
        source: 'rule:greenhouse',
        expected: val,
        status: 'filled',
        selector: sel,
      };
      trace.push(rec);
      filledRecords.push(rec);
    }

    // Greenhouse React-Select location autocomplete (`#candidate-location`)
    JH.throwIfCancelled();
    const locInput = document.querySelector('#candidate-location, input[id*="candidate-location"]');
    if (locInput && JH.isVisible(locInput) && !locInput.value) {
      const locText = [P.city, P.state, P.country].filter(Boolean).join(', ');
      if (locText) {
        const res = await JH.setCombobox(locInput, [locText, `${P.city}, ${P.state_abbr}`], 'Location');
        skipElements.add(locInput);
        const rec = {
          el: locInput,
          label: 'Location',
          widget: 'combobox',
          semanticKey: 'personal.location_full',
          source: 'rule:greenhouse',
          expected: res.selectedText || locText,
          status: res.ok ? 'filled' : 'failed',
          reason: res.reason,
          selector: JH.describeElementSelector(locInput),
        };
        trace.push(rec);
        if (res.ok) filledRecords.push(rec);
      }
    }

    // Delegate remaining fields (custom questions, React-Select EEO/sponsorship/education, resume PDF) to generic engine
    const more = await JH.adapters.Generic.fill({
      ...ctx,
      skipElements,
    });

    return filledRecords.concat(more);
  }

  JH.adapters.Greenhouse = {
    name: 'Greenhouse',
    fill: fillGreenhouse,
  };
})();
