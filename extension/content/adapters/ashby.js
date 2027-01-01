// Ashby adapter — handles Ashby's Yes/No button groups (`.ashby-application-form-input-yesno`),
// `_systemfield_*` React inputs, ARIA comboboxes, and resume PDF upload.
(() => {
  const JH = (window.JH = window.JH || {});
  JH.adapters = JH.adapters || {};

  async function fillAshby(ctx) {
    const { profile, answers, trace } = ctx;
    const filledRecords = [];

    // 1. Ashby Yes/No toggle button groups
    const yesNoGroups = Array.from(
      document.querySelectorAll('.ashby-application-form-input-yesno, [class*="yesno"]')
    ).filter(JH.isVisible);

    for (const group of yesNoGroups) {
      JH.throwIfCancelled();
      const buttons = Array.from(group.querySelectorAll('button')).filter(
        (b) => b.type === 'button' && !b.disabled && JH.isVisible(b)
      );
      if (buttons.length < 2) continue;
      if (buttons.some((b) => b.getAttribute('aria-pressed') === 'true' || /_active|selected/i.test(b.className))) {
        continue;
      }

      const entry = group.closest('.ashby-application-form-field-entry') || group.parentElement;
      const label = JH.txt(entry?.querySelector('label, legend')) || '';
      if (!label) continue;

      const info = JH.buildFieldInfo(group, label);
      const resolved = JH.resolveValueForField(group, info, profile, answers, 'yesno');
      if (!resolved) {
        trace.push({ label, widget: 'yesno', status: 'skipped_unknown', selector: '.ashby-application-form-input-yesno' });
        continue;
      }

      const res = JH.setButtonGroup(buttons, resolved.candidates, label);
      trace.push({
        label,
        widget: 'yesno',
        semanticKey: resolved.semanticKey,
        source: resolved.source,
        status: res.ok ? 'filled' : 'failed',
        reason: res.reason,
        selected: res.selectedText,
        selector: '.ashby-application-form-input-yesno',
      });
    }

    // 2. Remaining inputs, selects, comboboxes, radios, checkboxes, and resume PDF
    const more = await JH.adapters.Generic.fill(ctx);
    return filledRecords.concat(more);
  }

  JH.adapters.Ashby = {
    name: 'Ashby',
    fill: fillAshby,
  };
})();
