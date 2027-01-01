// Lever adapter — handles Lever's canonical fields (`name`, `email`, `phone`, `org`,
// `urls[LinkedIn]`, `urls[GitHub]`, `urls[Portfolio]`), location autocomplete, custom
// `.application-question` cards, EEO dropdowns, and resume upload.
(() => {
  const JH = (window.JH = window.JH || {});
  JH.adapters = JH.adapters || {};

  async function fillLever(ctx) {
    const { profile, trace } = ctx;
    const skipElements = new Set();
    const filledRecords = [];
    const P = profile.personal || {};
    const exp0 = (profile.experience && profile.experience[0]) || {};

    const directMap = [
      ['input[name="name"]', P.full_name || `${P.first_name} ${P.last_name}`.trim(), 'personal.full_name'],
      ['input[name="email"]', P.email, 'personal.email'],
      ['input[name="phone"]', P.phone, 'personal.phone'],
      ['input[name="org"]', exp0.company || '', 'experience.current_company'],
      ['input[name="urls[LinkedIn]"]', P.linkedin, 'personal.linkedin'],
      ['input[name="urls[GitHub]"]', P.github, 'personal.github'],
      ['input[name="urls[Portfolio]"]', P.portfolio, 'personal.portfolio'],
      ['input[name="urls[Twitter]"]', P.x_url, 'personal.x_url'],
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
        source: 'rule:lever',
        expected: val,
        status: 'filled',
        selector: sel,
      };
      trace.push(rec);
      filledRecords.push(rec);
    }

    // Lever location autocomplete (`input.location-input` / `input[name="location"]`)
    JH.throwIfCancelled();
    const locInput = document.querySelector('input[name="location"], input.location-input');
    if (locInput && JH.isVisible(locInput) && !locInput.value) {
      const locVal = [P.city, P.state_abbr || P.state].filter(Boolean).join(', ');
      if (locVal) {
        JH.setTextValue(locInput, P.city || locVal, { noBlur: true });
        locInput.dispatchEvent(new KeyboardEvent('keyup', { key: 'a', bubbles: true }));
        let match = null;
        const deadline = Date.now() + 1800;
        while (Date.now() < deadline) {
          await JH.fillSleep(200);
          const sug = Array.from(
            document.querySelectorAll('.dropdown-results > div, .dropdown-results li, .dropdown-container [role="option"], [class*="location"] [role="option"]')
          ).filter((n) => JH.isVisible(n) && JH.txt(n).length > 1);
          if (sug.length) {
            match = JH.pickBestOption(sug, [locVal, `${P.city}, ${P.state}`, P.city], 'Location');
            if (match) break;
          }
        }
        JH.throwIfCancelled();
        if (match) {
          JH.mouseClick(match);
          await JH.fillSleep(150);
        } else {
          // Do NOT blur on Lever location-input without a picked suggestion (Lever clears unpicked text on blur)
          JH.setTextValue(locInput, locVal, { noBlur: true });
        }
        skipElements.add(locInput);
        const rec = {
          el: locInput,
          label: 'Location',
          widget: 'text',
          semanticKey: 'personal.location_full',
          source: 'rule:lever',
          expected: match ? JH.txt(match) : locVal,
          status: 'filled',
          selector: JH.describeElementSelector(locInput),
        };
        trace.push(rec);
        filledRecords.push(rec);
      }
    }

    const more = await JH.adapters.Generic.fill({
      ...ctx,
      skipElements,
    });

    return filledRecords.concat(more);
  }

  JH.adapters.Lever = {
    name: 'Lever',
    fill: fillLever,
  };
})();
