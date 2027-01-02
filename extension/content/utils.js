// Shared utilities and namespace (`window.JH`) for Job Hunt Autofill content scripts.
(() => {
  const JH = (window.JH = window.JH || {});

  const US_STATES = {
    al: 'alabama', ak: 'alaska', az: 'arizona', ar: 'arkansas', ca: 'california',
    co: 'colorado', ct: 'connecticut', de: 'delaware', dc: 'district of columbia',
    fl: 'florida', ga: 'georgia', hi: 'hawaii', id: 'idaho', il: 'illinois',
    in: 'indiana', ia: 'iowa', ks: 'kansas', ky: 'kentucky', la: 'louisiana',
    me: 'maine', md: 'maryland', ma: 'massachusetts', mi: 'michigan', mn: 'minnesota',
    ms: 'mississippi', mo: 'missouri', mt: 'montana', ne: 'nebraska', nv: 'nevada',
    nh: 'new hampshire', nj: 'new jersey', nm: 'new mexico', ny: 'new york',
    nc: 'north carolina', nd: 'north dakota', oh: 'ohio', ok: 'oklahoma', or: 'oregon',
    pa: 'pennsylvania', ri: 'rhode island', sc: 'south carolina', sd: 'south dakota',
    tn: 'tennessee', tx: 'texas', ut: 'utah', vt: 'vermont', va: 'virginia',
    wa: 'washington', wv: 'west virginia', wi: 'wisconsin', wy: 'wyoming',
  };

  const MONTHS = [
    '', 'January', 'February', 'March', 'April', 'May', 'June',
    'July', 'August', 'September', 'October', 'November', 'December',
  ];

  // Collect recent runtime/console errors on the page for bug captures
  const recentErrors = [];
  window.addEventListener('error', (ev) => {
    recentErrors.push({
      kind: 'error',
      ts: new Date().toISOString(),
      message: String(ev.message || '').slice(0, 300),
      source: String(ev.filename || '').slice(0, 160),
    });
    if (recentErrors.length > 30) recentErrors.shift();
  });
  window.addEventListener('unhandledrejection', (ev) => {
    recentErrors.push({
      kind: 'unhandledrejection',
      ts: new Date().toISOString(),
      message: String(ev.reason?.message || ev.reason || '').slice(0, 300),
    });
    if (recentErrors.length > 30) recentErrors.shift();
  });

  JH.US_STATES = US_STATES;
  JH.MONTHS = MONTHS;
  JH.getRecentErrors = () => recentErrors.slice();

  class FillCancelledError extends Error {
    constructor() {
      super('Autofill stopped by user');
      this.name = 'FillCancelledError';
      this.isFillCancelled = true;
    }
  }
  JH.FillCancelledError = FillCancelledError;

  let activeFillController = null;

  JH.beginFillSession = () => {
    if (activeFillController) {
      try {
        activeFillController.abort();
      } catch {
        /* ignore */
      }
    }
    activeFillController = new AbortController();
    return activeFillController.signal;
  };

  JH.endFillSession = (signal) => {
    if (activeFillController && (!signal || activeFillController.signal === signal)) {
      activeFillController = null;
    }
  };

  JH.getActiveFillSignal = () => activeFillController?.signal || null;

  JH.cancelActiveFill = () => {
    if (!activeFillController || activeFillController.signal.aborted) return false;
    activeFillController.abort();
    return true;
  };

  JH.isFillCancelled = () => Boolean(activeFillController?.signal?.aborted);

  JH.throwIfCancelled = (signal = activeFillController?.signal) => {
    if (signal?.aborted) throw new FillCancelledError();
  };

  JH.sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  JH.fillSleep = (ms, signal = activeFillController?.signal) =>
    new Promise((resolve, reject) => {
      if (signal?.aborted) {
        reject(new FillCancelledError());
        return;
      }
      const onAbort = () => {
        clearTimeout(timer);
        reject(new FillCancelledError());
      };
      const timer = setTimeout(() => {
        signal?.removeEventListener('abort', onAbort);
        resolve();
      }, ms);
      signal?.addEventListener('abort', onAbort, { once: true });
    });

  JH.txt = (el) => String(el?.innerText || el?.textContent || '').replace(/\s+/g, ' ').trim();

  function isElementRendered(el) {
    if (!el || !el.isConnected) return false;
    const style = window.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) {
      return false;
    }
    if (el.offsetParent !== null) return true;
    const rects = el.getClientRects();
    return rects.length > 0 && rects[0].width > 0 && rects[0].height > 0;
  }

  function hasHiddenAncestor(el) {
    let cur = el?.parentElement;
    while (cur && cur !== document.documentElement) {
      const style = window.getComputedStyle(cur);
      if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) {
        return true;
      }
      cur = cur.parentElement;
    }
    return false;
  }

  JH.isVisible = (el) => {
    if (!el || !el.isConnected) return false;
    if (el.closest('#jh-autofill-root, [data-jh-ui="true"]')) return false;
    if (isElementRendered(el)) return true;

    // Workday Canvas Kit, MUI, Radix, and Tailwind visually hide native radio/checkbox inputs
    // with `opacity: 0` or `sr-only` clipping while rendering a visible custom label/control.
    if (el.tagName === 'INPUT' && (el.type === 'radio' || el.type === 'checkbox')) {
      const style = window.getComputedStyle(el);
      if (style.visibility === 'hidden') return false;
      if (hasHiddenAncestor(el)) return false;
      const assocLabel =
        (el.id && document.querySelector(`label[for="${CSS.escape(el.id)}"]`)) ||
        el.closest('label');
      if (assocLabel && isElementRendered(assocLabel)) return true;
      if (style.display !== 'none') {
        const parent = el.parentElement;
        if (
          parent &&
          parent !== document.body &&
          parent !== document.documentElement &&
          isElementRendered(parent)
        ) {
          return true;
        }
      }
    }
    return false;
  };

  JH.normalizeText = (s) =>
    String(s || '')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, ' ')
      .trim();

  JH.expandPlaceWords = (text) =>
    JH.normalizeText(text)
      .replace(/\bu s a?\b/g, 'united states')
      .split(' ')
      .filter(Boolean)
      .map((w) => {
        if (US_STATES[w]) return US_STATES[w];
        if (w === 'us' || w === 'usa') return 'united states';
        if (w === 'uk') return 'united kingdom';
        return w;
      })
      .join(' ');

  JH.matchesDomain = (host, domain) => {
    const h = String(host || '').toLowerCase();
    const d = String(domain || '').toLowerCase();
    return h === d || h.endsWith(`.${d}`);
  };

  JH.escapeRegex = (s) => String(s).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

  JH.hostCall = (action, payload = {}, opts = {}) =>
    new Promise((resolve, reject) => {
      const signal = opts?.signal;
      if (signal?.aborted) {
        reject(new FillCancelledError());
        return;
      }
      let settled = false;
      const onAbort = () => {
        if (settled) return;
        settled = true;
        reject(new FillCancelledError());
      };
      signal?.addEventListener('abort', onAbort, { once: true });

      chrome.runtime.sendMessage({ type: 'JH_HOST_CALL', action, payload }, (res) => {
        signal?.removeEventListener('abort', onAbort);
        if (settled) return;
        settled = true;
        if (chrome.runtime.lastError) {
          reject(new Error(chrome.runtime.lastError.message));
          return;
        }
        if (!res || !res.ok) {
          reject(new Error(res?.error || `Native host call failed: ${action}`));
          return;
        }
        resolve(res.data);
      });
    });

  // Synchronous bridge call into `content/page-bridge.js` (MAIN world) for React fiber handlers.
  let bridgeSeq = 0;
  JH.bridgeCall = (el, op, extra = {}) => {
    if (!el || !el.isConnected) return { ok: false, reason: 'disconnected' };
    const bridgeId = `jh-b-${++bridgeSeq}`;
    const reqId = `jh-r-${bridgeSeq}`;
    el.setAttribute('data-jh-bridge-id', bridgeId);
    let response = null;
    const onResp = (ev) => {
      if (ev.detail?.reqId === reqId) {
        response = ev.detail.result;
      }
    };
    window.addEventListener('jh-bridge-response', onResp);
    try {
      window.dispatchEvent(
        new CustomEvent('jh-bridge-request', {
          detail: { reqId, bridgeId, op, ...extra },
        })
      );
    } finally {
      window.removeEventListener('jh-bridge-response', onResp);
      el.removeAttribute('data-jh-bridge-id');
    }
    return response || { ok: false, reason: 'bridge-no-response' };
  };

  // Locate the enclosing container for a radio or checkbox choice group (including nameless
  // CSS-in-JS / flex-wrapped groups like Gem where inputs share no `name` and no <fieldset>).
  JH.getChoiceGroup = (el) => {
    if (!el || (el.type !== 'radio' && el.type !== 'checkbox')) return null;
    const kind = el.type;
    const explicit = el.closest(
      'fieldset, [role="radiogroup"], [role="group"], .application-question, .ashby-application-form-field-entry, [data-automation-id^="formField-"]'
    );
    if (explicit) return explicit;

    let optList = null;
    let cur = el.parentElement;
    for (let depth = 0; depth < 4 && cur && cur !== document.body; depth++) {
      const allControls = cur.querySelectorAll('input:not([type="hidden"]), select, textarea');
      const sameKind = cur.querySelectorAll(`input[type="${kind}"]`);
      if (sameKind.length >= 2 && sameKind.length === allControls.length) {
        const multiChild = Array.from(cur.children).some(
          (ch) => ch.querySelectorAll(`input[type="${kind}"]`).length > 1
        );
        if (!multiChild) {
          optList = cur;
          break;
        }
      }
      cur = cur.parentElement;
    }
    if (!optList) return null;

    const targetCount = optList.querySelectorAll(`input[type="${kind}"]`).length;
    let box = optList;
    let p = optList.parentElement;
    for (let up = 0; up < 6 && p && p !== document.body; up++) {
      const allControls = p.querySelectorAll('input:not([type="hidden"]), select, textarea');
      if (allControls.length !== targetCount) break;
      box = p;
      p = p.parentElement;
    }
    return box;
  };

  // Extract question text for a radio/checkbox group (not the individual "Yes"/"No" option label)
  JH.getRadioGroupQuestion = (el) => {
    let box = JH.getChoiceGroup(el);
    if (!box) {
      let p = el.parentElement;
      for (let k = 0; k < 6 && p; k++) {
        if (p.querySelectorAll('input[type="radio"], input[type="checkbox"]').length >= 2) {
          box = p;
          break;
        }
        p = p.parentElement;
      }
    }
    if (!box) return '';
    const legend = box.querySelector('legend');
    if (legend && JH.txt(legend)) return JH.txt(legend);
    const labelledBy = box.getAttribute('aria-labelledby');
    if (labelledBy) {
      const parts = labelledBy
        .split(/\s+/)
        .map((id) => document.getElementById(id))
        .filter(Boolean)
        .map((n) => JH.txt(n))
        .filter(Boolean);
      if (parts.length) return parts.join(' ');
    }
    const optionLabels = Array.from(box.querySelectorAll('input[type="radio"], input[type="checkbox"]'))
      .map((i) => i.closest('label') || (i.id && document.querySelector(`label[for="${CSS.escape(i.id)}"]`)))
      .filter(Boolean);
    const isOpt = (node) => optionLabels.some((o) => o === node || o.contains(node) || node.contains(o));
    const isPromptNode = (n, minLen = 5) => {
      if (n.closest('[data-jh-ui="true"]')) return false;
      const t = JH.txt(n);
      return t && t.length >= minLen && t.length < 450 && !isOpt(n) && !n.querySelector('input, select, textarea');
    };
    const explicitTitle = Array.from(
      box.querySelectorAll(
        '.ashby-application-form-question-title, .application-label, [data-automation-id*="label"], [class*="bodyImportant"], [class*="label"], label, h2, h3, h4'
      )
    ).find((n) => !n.closest('.ashby-application-form-question-description') && isPromptNode(n, 2));
    if (explicitTitle) return JH.txt(explicitTitle);
    const primary = Array.from(box.querySelectorAll('p, span')).find((n) => isPromptNode(n, 5));
    if (primary) return JH.txt(primary);
    const fallback = Array.from(box.querySelectorAll('div')).find((n) => isPromptNode(n, 5));
    return fallback ? JH.txt(fallback) : '';
  };

  const PLACEHOLDER_LABEL_RE = /^(select\s+one|select|choose|please\s+select|required)(\s+required)?$/i;

  JH.getFieldLabel = (el) => {
    if (!el) return '';
    if (el.type === 'radio') {
      const gq = JH.getRadioGroupQuestion(el);
      if (gq) return gq.replace(/\*/g, '').replace(/\s+/g, ' ').trim();
    }
    if (el.type === 'checkbox') {
      const cbBox = JH.getChoiceGroup?.(el);
      const cbCount = cbBox ? cbBox.querySelectorAll('input[type="checkbox"]').length : 1;
      if (cbCount >= 2) {
        const gq = JH.getRadioGroupQuestion(el);
        if (gq) return gq.replace(/\*/g, '').replace(/\s+/g, ' ').trim();
      }
    }

    // 1. Explicit aria-labelledby
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      const parts = labelledBy
        .split(/\s+/)
        .map((id) => document.getElementById(id))
        .filter((n) => n && n !== el)
        .map((n) => JH.txt(n))
        .filter((t) => t && !PLACEHOLDER_LABEL_RE.test(t));
      if (parts.length) return parts.join(' ').replace(/\*/g, '').trim();
    }

    // 2. Explicit <label for="...">
    if (el.id) {
      const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (lbl && JH.txt(lbl) && !PLACEHOLDER_LABEL_RE.test(JH.txt(lbl))) {
        return JH.txt(lbl).replace(/\*/g, '').trim();
      }
    }

    // 3. aria-label (ignore Workday placeholder labels like "Select One Required")
    const aria = (el.getAttribute('aria-label') || '').replace(/\*/g, '').trim();
    if (aria && !PLACEHOLDER_LABEL_RE.test(aria)) return aria;

    // 4. ATS dedicated question labels (Lever, Ashby, Workday primaryQuestionnaire / formField)
    const rawAtsBox = el.closest(
      '.application-question, [class*="application-question"], .ashby-application-form-field-entry, [data-automation-id^="formField-"], [data-fkit-id^="primaryQuestionnaire"], [data-fkit-id^="secondaryQuestionnaire"], fieldset'
    );
    const nonChoiceCount = (node) =>
      node.querySelectorAll('input:not([type="hidden"]):not([type="radio"]):not([type="checkbox"]), select, textarea').length;
    const atsBox = rawAtsBox && (rawAtsBox.tagName !== 'FIELDSET' || nonChoiceCount(rawAtsBox) <= 1) ? rawAtsBox : null;
    if (atsBox) {
      const dedicated = Array.from(
        atsBox.querySelectorAll('.application-label, label, legend, [data-automation-id="richText"], [data-automation-id*="label"], p')
      ).find((n) => {
        if (n.contains(el) || n.closest('[data-jh-ui="true"]')) return false;
        if (n.tagName === 'LABEL' && n.htmlFor && n.htmlFor !== el.id) return false;
        const t = JH.txt(n).replace(/\*/g, '').trim();
        return t && t.length >= 3 && !PLACEHOLDER_LABEL_RE.test(t);
      });
      if (dedicated) {
        return JH.txt(dedicated).replace(/\*/g, '').trim();
      }
    }

    // 5. Wrapping <label>
    const wrapLabel = el.closest('label');
    if (wrapLabel) {
      const clone = wrapLabel.cloneNode(true);
      clone.querySelectorAll('input, select, textarea, [data-jh-ui="true"]').forEach((n) => n.remove());
      const t = JH.txt(clone);
      if (t) return t.replace(/\*/g, '').trim();
    }

    // 6. Placeholder
    if (el.placeholder && el.placeholder.trim()) {
      return el.placeholder.replace(/\*/g, '').trim();
    }

    // 7. Nearest single-control fieldset legend or ancestor label (bounded walk — never cross into multi-field containers!)
    const fs = el.closest('fieldset');
    if (fs && nonChoiceCount(fs) <= 1) {
      const leg = fs.querySelector('legend');
      if (leg && JH.txt(leg)) return JH.txt(leg).replace(/\*/g, '').trim();
    }

    let parent = el.parentElement;
    for (let depth = 0; depth < 5 && parent && parent !== document.body; depth++) {
      if (nonChoiceCount(parent) > 1) break;
      const lbls = Array.from(parent.querySelectorAll(':scope > label, :scope > .label, :scope > legend, :scope > div > label'));
      const lbl = lbls.find(
        (n) => !n.closest('[data-jh-ui="true"]') && !(n.tagName === 'LABEL' && n.htmlFor && n.htmlFor !== el.id) && JH.txt(n)
      );
      if (lbl) {
        return JH.txt(lbl).replace(/\*/g, '').trim();
      }
      parent = parent.parentElement;
    }

    // 8. CSS-in-JS / flex-wrapped field labels (e.g. Gem): walk up single-control wrappers
    // and check a pure-text preceding sibling block (<span> or <div><span>Label *</span></div>).
    let cur = el;
    for (let depth = 0; depth < 6 && cur && cur.parentElement && cur.parentElement !== document.body; depth++) {
      const p = cur.parentElement;
      const controlCount = p.querySelectorAll('input:not([type="hidden"]), select, textarea').length;
      if (controlCount > 1) break;
      let prev = cur.previousElementSibling;
      while (prev) {
        if (!prev.closest('[data-jh-ui="true"]') && !prev.querySelector('input, select, textarea, button')) {
          const headingSel = '[class*="bodyImportant"], [class*="label"], label, h2, h3, h4, p, span';
          const primaryNode = prev.matches?.(headingSel)
            ? prev
            : prev.querySelector(headingSel) || prev;
          let t = JH.txt(primaryNode).replace(/\*/g, '').replace(/\s+/g, ' ').trim();
          if (!t && primaryNode !== prev) {
            t = JH.txt(prev).replace(/\*/g, '').replace(/\s+/g, ' ').trim();
          }
          if (t && t.length >= 2 && t.length <= 240 && !PLACEHOLDER_LABEL_RE.test(t)) {
            return t;
          }
        }
        prev = prev.previousElementSibling;
      }
      cur = p;
    }

    return (el.getAttribute('data-automation-id') || el.name || el.id || '').replace(/[_-]+/g, ' ').trim();
  };

  JH.getOptionLabel = (inputEl) => {
    if (!inputEl) return '';
    if (inputEl.id) {
      const lbl = document.querySelector(`label[for="${CSS.escape(inputEl.id)}"]`);
      if (lbl && JH.txt(lbl)) return JH.txt(lbl);
    }
    const wrap = inputEl.closest('label');
    if (wrap) {
      const clone = wrap.cloneNode(true);
      clone.querySelectorAll('input').forEach((n) => n.remove());
      const t = JH.txt(clone);
      if (t) return t;
    }
    return String(inputEl.getAttribute('aria-label') || inputEl.value || '').trim();
  };

  JH.describeElementSelector = (el) => {
    if (!el) return '';
    const bits = [el.tagName.toLowerCase()];
    const daid = el.getAttribute('data-automation-id');
    if (daid) bits.push(`[data-automation-id="${daid}"]`);
    if (el.id) bits.push(`#${el.id}`);
    if (el.name) bits.push(`[name="${el.name}"]`);
    if (el.type && el.tagName === 'INPUT') bits.push(`[type="${el.type}"]`);
    return bits.join('');
  };

  // Sanitize form DOM for "Capture Bug" snapshots: removes scripts, extension UI, and redacts personal values
  JH.captureSanitizedFormHtml = () => {
    const formRoot =
      document.querySelector('[data-automation-id="applyFlowPage"], #application_form, form[action*="apply"], .application-form, main form, form') ||
      document.querySelector('main, [role="main"]') ||
      document.body;
    if (!formRoot) return '';

    const clone = formRoot.cloneNode(true);
    clone
      .querySelectorAll('script, style, noscript, svg, iframe, #jh-autofill-root, [data-jh-ui="true"]')
      .forEach((n) => n.remove());

    clone.querySelectorAll('input, textarea').forEach((el) => {
      const t = (el.getAttribute('type') || 'text').toLowerCase();
      if (['radio', 'checkbox', 'submit', 'button', 'hidden'].includes(t)) return;
      if (el.tagName === 'TEXTAREA') {
        if (el.textContent && el.textContent.trim()) {
          el.textContent = `[REDACTED:${el.textContent.trim().length}chars]`;
        }
      } else if (el.getAttribute('value')) {
        el.setAttribute('value', '[REDACTED]');
      }
      el.removeAttribute('data-jh-bridge-id');
    });

    // Cap snapshot at 250 KB so native messaging stays well under 1 MiB
    return clone.outerHTML.slice(0, 250_000);
  };

  JH.parseYesNo = (val) => {
    const t = JH.normalizeText(val);
    if (!t || /^(decline|prefer not|n a|none|unknown)$/.test(t)) return null;
    if (/^(yes|y|true|authorized|citizen)\b/.test(t)) return 'yes';
    if (/^(no|n|false)\b/.test(t)) return 'no';
    return null;
  };
})();
