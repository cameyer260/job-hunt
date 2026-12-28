// Runs in the page's MAIN world so it can access React's `__reactProps$*` / `_valueTracker`
// on controlled inputs (Workday repeating panels, segmented Month/Year dates, searchable
// typeaheads, Ashby/Greenhouse React forms) where isolated-world synthetic DOM events are ignored.
// Communicates strictly via tagged synchronous CustomEvents with the isolated content script.

(() => {
  if (window.__JH_PAGE_BRIDGE_LOADED__) return;
  window.__JH_PAGE_BRIDGE_LOADED__ = true;

  function findReactProps(el) {
    if (!el) return null;
    const key = Object.keys(el).find(
      (k) => k.startsWith('__reactProps$') || k.startsWith('__reactEventHandlers$')
    );
    return key ? el[key] : null;
  }

  function getNativeSetter(el) {
    const proto = Object.getPrototypeOf(el);
    let desc = Object.getOwnPropertyDescriptor(proto, 'value');
    if (!desc || !desc.set) {
      desc =
        el.tagName === 'TEXTAREA'
          ? Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')
          : el.tagName === 'SELECT'
            ? Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value')
            : Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value');
    }
    return desc && desc.set ? desc.set : null;
  }

  function makeSyntheticEvent(el, type, extra = {}) {
    return {
      target: el,
      currentTarget: el,
      type,
      bubbles: true,
      cancelable: true,
      defaultPrevented: false,
      isTrusted: true,
      nativeEvent: new Event(type, { bubbles: true }),
      preventDefault() {
        this.defaultPrevented = true;
      },
      stopPropagation() {},
      persist() {},
      ...extra,
    };
  }

  function setReactValue(el, value, opts = {}) {
    if (!el) return { ok: false, reason: 'missing-el' };
    const strVal = String(value ?? '');
    const setter = getNativeSetter(el);
    const props = findReactProps(el);

    try {
      el.focus({ preventScroll: true });
    } catch {
      try {
        el.focus();
      } catch {
        /* ignore */
      }
    }
    el.dispatchEvent(new FocusEvent('focus', { bubbles: false }));
    el.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));

    const prevValue = el.value;
    if (setter) {
      setter.call(el, strVal);
    } else {
      el.value = strVal;
    }

    // Reset React's internal value tracker so React recognizes a change even when setting same-ish text
    if (el._valueTracker) {
      try {
        el._valueTracker.setValue(prevValue === strVal ? '' : prevValue);
      } catch {
        /* ignore */
      }
    }

    try {
      el.dispatchEvent(
        new InputEvent('input', {
          bubbles: true,
          cancelable: true,
          data: strVal,
          inputType: 'insertText',
        })
      );
    } catch {
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }

    if (props && typeof props.onChange === 'function') {
      try {
        props.onChange(makeSyntheticEvent(el, 'change'));
      } catch {
        /* ignore */
      }
    }

    el.dispatchEvent(new Event('change', { bubbles: true }));

    if (!opts.noBlur) {
      if (props && typeof props.onBlur === 'function') {
        try {
          props.onBlur(makeSyntheticEvent(el, 'blur'));
        } catch {
          /* ignore */
        }
      }
      el.dispatchEvent(new FocusEvent('blur', { bubbles: false }));
      el.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
      try {
        el.blur();
      } catch {
        /* ignore */
      }
    }

    return {
      ok: true,
      domValue: el.value,
      hadReactProps: Boolean(props),
      reactValue: props && typeof props.value === 'string' ? props.value : null,
    };
  }

  function triggerSearchKey(el, value, key = 'Enter') {
    if (!el) return { ok: false };
    const strVal = String(value ?? '');
    setReactValue(el, strVal, { noBlur: true });
    const props = findReactProps(el);
    const keyCode = key === 'Tab' ? 9 : key === 'Enter' ? 13 : 0;

    el.dispatchEvent(
      new KeyboardEvent('keydown', { key, code: key, keyCode, which: keyCode, bubbles: true, cancelable: true })
    );
    if (props && typeof props.onKeyDown === 'function') {
      try {
        props.onKeyDown(
          makeSyntheticEvent(el, 'keydown', {
            key,
            code: key,
            keyCode,
            which: keyCode,
            target: { value: strVal },
          })
        );
      } catch {
        /* ignore */
      }
    }
    el.dispatchEvent(
      new KeyboardEvent('keyup', { key, code: key, keyCode, which: keyCode, bubbles: true, cancelable: true })
    );
    if (props && typeof props.onKeyUp === 'function') {
      try {
        props.onKeyUp(
          makeSyntheticEvent(el, 'keyup', {
            key,
            code: key,
            keyCode,
            which: keyCode,
            target: { value: strVal },
          })
        );
      } catch {
        /* ignore */
      }
    }
    return { ok: true, hadReactProps: Boolean(props) };
  }

  function blurReactElement(el) {
    if (!el) return { ok: false, reason: 'missing-el' };
    const props = findReactProps(el);
    if (props && typeof props.onBlur === 'function') {
      try {
        props.onBlur(makeSyntheticEvent(el, 'blur'));
      } catch {
        /* ignore */
      }
    }
    el.dispatchEvent(new FocusEvent('blur', { bubbles: false }));
    el.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    try {
      el.blur();
    } catch {
      /* ignore */
    }
    return { ok: true, hadReactProps: Boolean(props) };
  }

  function inspectReactState(el) {
    if (!el) return { hadReactProps: false, reactValue: null, domValue: '' };
    const props = findReactProps(el);
    return {
      hadReactProps: Boolean(props),
      reactValue: props && typeof props.value === 'string' ? props.value : null,
      domValue: el.value ?? '',
    };
  }

  window.addEventListener('jh-bridge-request', (ev) => {
    const detail = ev.detail || {};
    const target = detail.bridgeId
      ? document.querySelector(`[data-jh-bridge-id="${CSS.escape(detail.bridgeId)}"]`)
      : null;
    let result = { ok: false, reason: 'unknown-op' };
    try {
      if (detail.op === 'setVal') {
        result = setReactValue(target, detail.value, detail.opts || {});
      } else if (detail.op === 'blur') {
        result = blurReactElement(target);
      } else if (detail.op === 'searchKey') {
        result = triggerSearchKey(target, detail.value, detail.key || 'Enter');
      } else if (detail.op === 'inspect') {
        result = inspectReactState(target);
      }
    } catch (err) {
      result = { ok: false, error: String(err?.message || err) };
    }
    window.dispatchEvent(
      new CustomEvent('jh-bridge-response', {
        detail: { reqId: detail.reqId, result },
      })
    );
  });
})();
