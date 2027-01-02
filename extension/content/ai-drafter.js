// Inline "✦ Draft" AI buttons next to every visible open-ended question +
// batch "✦ Draft All Visible Open Questions" handler (drops answers straight into inputs to edit in place).
(() => {
  const JH = (window.JH = window.JH || {});

  // Never attach AI draft buttons to standard identity / address / date / repeating-experience inputs
  const SKIP_DAID_RE =
    /^(legalName|preferredName|addressSection|phone|email|jobTitle|company|location|description|school|gpa|dateSection|searchBox|linkedin|name)/i;

  // Never attach AI draft buttons to anti-bot honeypots or conditional follow-up textareas
  const SKIP_OPEN_Q_LABEL_RE =
    /\b(leave\s+(this\s+)?(question|field|box)\s+blank|do\s+not\s+(fill|answer|complete)|automated\s+submissions?|bot\s+detection|honeypot|list\s+all\s+other\s+legal\s+full\s+name|name\s+of\s+the\s+.*\s+company\s+you\s+were\s+engaged\s+with|please\s+answer\s+in\s+mm\s*\/\s*yyyy|optional\s+comments?\s+on\s+gpa)\b|^(?:\(?optional\)?\s*)?(?:should\s+you\s+require\s+sponsorship|if\s+(?:yes|so|other|applicable|"[^"]+"|you\s+(?:answered\s+[“"']?(?:yes|no)[”"']?|selected\b|were\s+referred|have\s+worked|are\s+related)|(?:the\s+)?above(?:\s+answer)?\s+(?:is|if|was)\s+yes))\b/i;

  function isOpenEndedField(el) {
    if (!el || !JH.isVisible(el) || el.disabled || el.readOnly) return false;
    if (el.closest('#jh-autofill-root, [data-jh-ui="true"]')) return false;
    if (JH.isSearchControl?.(el)) return false;

    const daid = el.getAttribute('data-automation-id') || '';
    if (daid && SKIP_DAID_RE.test(daid)) return false;

    // Skip Workday repeating work-experience and education boxes (legacy daid & modern WD115 id/name)
    if (el.closest('[data-automation-id="workExperienceSection"], [data-automation-id="educationSection"]')) {
      return false;
    }
    const idName = `${el.id || ''} ${el.name || ''}`;
    if (/workexperience|education-\d+|roledescription/i.test(idName)) {
      return false;
    }

    const info = JH.buildFieldInfo(el);
    if (SKIP_OPEN_Q_LABEL_RE.test(info.rawLabel || '')) return false;
    // If deterministic semantic rule matches a standard identity/address/link/EEO/work-auth field, skip AI button
    if (JH.mapSemanticKey(info)) return false;

    if (el.tagName === 'TEXTAREA') {
      return Boolean(info.rawLabel && info.rawLabel.length >= 4);
    }

    if (el.tagName === 'INPUT' && (el.type === 'text' || !el.type)) {
      if (el.getAttribute('role') === 'combobox' || el.getAttribute('aria-autocomplete')) return false;
      // Treat text inputs as open-ended questions when the label reads like a prompt/question
      const lbl = info.rawLabel;
      if (!lbl || lbl.length < 14) return false;
      return /\?|why|describe|tell us|explain|what|how|project|interest|motivation|additional|anything else|comment|note|about yourself/i.test(
        lbl
      );
    }

    return false;
  }

  function findVisibleOpenQuestions() {
    const candidates = Array.from(document.querySelectorAll('textarea, input[type="text"], input:not([type])'));
    const out = [];
    let seq = 0;
    for (const el of candidates) {
      if (!isOpenEndedField(el)) continue;
      let qid = el.getAttribute('data-jh-qid');
      if (!qid) {
        qid = `q-${++seq}-${Date.now().toString(36).slice(-4)}`;
        el.setAttribute('data-jh-qid', qid);
      }
      const label = JH.getFieldLabel(el);
      const maxLen = el.maxLength && el.maxLength > 0 && el.maxLength < 100000 ? el.maxLength : null;
      out.push({ id: qid, el, question: label, maxLength: maxLen });
    }
    return out;
  }

  function styleInlineButton(btn, variant = 'primary') {
    btn.type = 'button';
    btn.setAttribute('data-jh-ui', 'true');
    Object.assign(btn.style, {
      display: 'inline-flex',
      alignItems: 'center',
      gap: '4px',
      padding: '3px 9px',
      fontSize: '11.5px',
      fontWeight: '600',
      lineHeight: '1.3',
      borderRadius: '999px',
      cursor: 'pointer',
      fontFamily: '-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif',
      border: variant === 'primary' ? '1px solid #7c3aed' : '1px solid #475569',
      background: variant === 'primary' ? '#6d28d9' : '#1e293b',
      color: '#ffffff',
      boxShadow: '0 1px 2px rgba(0,0,0,0.18)',
    });
  }

  function attachInlineControls(item, getJobContext) {
    const { el, question, maxLength } = item;
    const existingBar = document.querySelector(`[data-jh-draft-bar="${CSS.escape(item.id)}"]`);
    if (existingBar && existingBar.isConnected) return;
    el.dataset.jhDraftAttached = '1';

    const bar = document.createElement('div');
    bar.setAttribute('data-jh-ui', 'true');
    bar.setAttribute('data-jh-draft-bar', item.id);
    Object.assign(bar.style, {
      display: 'flex',
      alignItems: 'center',
      gap: '6px',
      margin: '4px 0 6px',
      flexWrap: 'wrap',
    });

    const draftBtn = document.createElement('button');
    draftBtn.textContent = '✦ Draft';
    draftBtn.title = 'Draft an answer with AI straight into this input';
    styleInlineButton(draftBtn, 'primary');

    const shorterBtn = document.createElement('button');
    shorterBtn.textContent = '↓ Shorter';
    shorterBtn.title = 'Make the current answer shorter and punchier';
    styleInlineButton(shorterBtn, 'secondary');
    shorterBtn.style.display = 'none';

    const regenBtn = document.createElement('button');
    regenBtn.textContent = '↻';
    regenBtn.title = 'Regenerate a fresh alternative angle';
    styleInlineButton(regenBtn, 'secondary');
    regenBtn.style.display = 'none';

    const statusSpan = document.createElement('span');
    statusSpan.setAttribute('data-jh-ui', 'true');
    Object.assign(statusSpan.style, {
      fontSize: '11px',
      color: '#64748b',
      fontFamily: '-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif',
    });

    async function runDraft(mode) {
      const buttons = [draftBtn, shorterBtn, regenBtn];
      buttons.forEach((b) => {
        b.disabled = true;
        b.style.opacity = '0.6';
      });
      statusSpan.textContent = mode === 'shorter' ? 'Shortening…' : 'Drafting…';
      try {
        const ctx = getJobContext();
        const res = await JH.hostCall('draft_answer', {
          question,
          company: ctx.company || '',
          role: ctx.role || '',
          job_description: ctx.jobDescription || '',
          max_length: maxLength,
          mode,
          existing_draft: el.value || '',
        });
        if (res?.answer) {
          JH.setTextValue(el, res.answer);
          shorterBtn.style.display = 'inline-flex';
          regenBtn.style.display = 'inline-flex';
          draftBtn.textContent = '✦ Drafted';
          statusSpan.textContent = `${res.harness}${res.model ? `/${res.model.split('/').pop()}` : ''} · edit freely`;
        } else {
          statusSpan.textContent = 'Empty response';
        }
      } catch (err) {
        statusSpan.textContent = `Error: ${err.message}`;
      } finally {
        buttons.forEach((b) => {
          b.disabled = false;
          b.style.opacity = '1';
        });
      }
    }

    draftBtn.addEventListener('click', (e) => {
      e.preventDefault();
      e.stopPropagation();
      runDraft('draft');
    });
    shorterBtn.addEventListener('click', (e) => {
      e.preventDefault();
      e.stopPropagation();
      runDraft('shorter');
    });
    regenBtn.addEventListener('click', (e) => {
      e.preventDefault();
      e.stopPropagation();
      runDraft('regenerate');
    });

    bar.append(draftBtn, shorterBtn, regenBtn, statusSpan);
    el.insertAdjacentElement('beforebegin', bar);
  }

  function scanAndInjectInlineDraftButtons(getJobContext) {
    const items = findVisibleOpenQuestions();
    for (const item of items) {
      attachInlineControls(item, getJobContext);
    }
    return items;
  }

  async function draftAllVisibleOpenQuestions(getJobContext, opts = {}) {
    const all = scanAndInjectInlineDraftButtons(getJobContext);
    const targets = opts.overwrite
      ? all
      : all.filter((item) => !(item.el.value && item.el.value.trim().length > 0));

    if (!targets.length) {
      return {
        totalVisible: all.length,
        drafted: 0,
        message: all.length
          ? 'All visible open questions already have answers.'
          : 'No visible open-ended questions found on this page.',
      };
    }

    const ctx = getJobContext();
    const res = await JH.hostCall('draft_batch', {
      company: ctx.company || '',
      role: ctx.role || '',
      job_description: ctx.jobDescription || '',
      questions: targets.map((t) => ({
        id: t.id,
        question: t.question,
        max_length: t.maxLength,
        existing_value: t.el.value || '',
      })),
    });

    const answers = res?.answers || {};
    let drafted = 0;
    for (const t of targets) {
      const ans = answers[t.id];
      if (typeof ans === 'string' && ans.trim()) {
        JH.setTextValue(t.el, ans.trim());
        drafted++;
        const bar = document.querySelector(`[data-jh-draft-bar="${CSS.escape(t.id)}"]`);
        if (bar) {
          const btns = bar.querySelectorAll('button');
          if (btns[0]) btns[0].textContent = '✦ Drafted';
          if (btns[1]) btns[1].style.display = 'inline-flex';
          if (btns[2]) btns[2].style.display = 'inline-flex';
        }
      }
    }

    return {
      totalVisible: all.length,
      drafted,
      harness: res?.harness,
      model: res?.model,
      message: `Drafted ${drafted}/${targets.length} open question${targets.length === 1 ? '' : 's'} into inputs.`,
    };
  }

  JH.findVisibleOpenQuestions = findVisibleOpenQuestions;
  JH.scanAndInjectInlineDraftButtons = scanAndInjectInlineDraftButtons;
  JH.draftAllVisibleOpenQuestions = draftAllVisibleOpenQuestions;
})();
