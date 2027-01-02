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

    // Reserve Lever location autocomplete so Generic sweep doesn't fill & blur it prematurely
    const locInput = document.querySelector('input[name="location"], input.location-input');
    if (locInput && JH.isVisible(locInput) && !locInput.value) {
      skipElements.add(locInput);
    }

    const more = await JH.adapters.Generic.fill({
      ...ctx,
      skipElements,
    });

    // Run Lever location autocomplete LAST so subsequent field focus doesn't blur/clear unpicked text
    JH.throwIfCancelled();
    if (locInput && JH.isVisible(locInput) && !locInput.value) {
      const locVal = [P.city, P.state_abbr || P.state].filter(Boolean).join(', ');
      if (locVal) {
        const queries = [locVal, P.city].filter((v, i, a) => v && a.indexOf(v) === i);
        let match = null;
        for (const q of queries) {
          JH.throwIfCancelled();
          JH.setTextValue(locInput, q, { noBlur: true });
          locInput.dispatchEvent(new KeyboardEvent('keyup', { key: 'a', bubbles: true }));
          const deadline = Date.now() + 1000;
          while (Date.now() < deadline) {
            await JH.fillSleep(180);
            const sug = Array.from(
              document.querySelectorAll(
                '.dropdown-results > *, .dropdown-results li, .dropdown-location, .dropdown-container [role="option"], [class*="location"] [role="option"], .pac-item'
              )
            ).filter((n) => JH.isVisible(n) && JH.txt(n).length > 1);
            if (sug.length) {
              match = JH.pickBestOption(sug, [locVal, `${P.city}, ${P.state}`, P.city], 'Location') || sug[0];
              if (match) break;
            }
          }
          if (match) break;
        }
        JH.throwIfCancelled();
        if (match) {
          JH.mouseClick(match);
          await JH.fillSleep(150);
          const rec = {
            el: locInput,
            label: 'Location',
            widget: 'text',
            semanticKey: 'personal.location_full',
            source: 'rule:lever',
            expected: JH.txt(match),
            status: 'filled',
            selector: JH.describeElementSelector(locInput),
          };
          trace.push(rec);
          filledRecords.push(rec);
        } else {
          JH.setTextValue(locInput, locVal, { noBlur: true });
          const rec = {
            el: locInput,
            label: 'Location',
            widget: 'text',
            semanticKey: 'personal.location_full',
            source: 'rule:lever',
            expected: locVal,
            status: 'filled',
            selector: JH.describeElementSelector(locInput),
          };
          trace.push(rec);
          filledRecords.push(rec);
        }
      }
    }

    return filledRecords.concat(more);
  }

  JH.adapters.Lever = {
    name: 'Lever',
    fill: fillLever,
  };
})();
