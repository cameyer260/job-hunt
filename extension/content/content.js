// Main content script orchestrator (runs in top frame and iframes via `all_frames: true`).
// Coordinates ATS adapter selection, 300ms read-back verification, inline & batch AI drafting,
// automatic fill trace logging, Capture Bug snapshots, Answer Memory learning, and tracker sync.
(() => {
  if (window.__JH_CONTENT_INIT__) return;
  window.__JH_CONTENT_INIT__ = true;

  const JH = (window.JH = window.JH || {});
  const isTopFrame = window === window.top;

  let cachedData = null; // { profile, answers, ai_autofill }
  let overlay = null;
  let lastTrace = null;
  let mutationTimer = null;
  let mutationObserver = null;
  let dismissed = false;
  let isAutofilling = false;
  let lastUrl = location.href;

  async function ensureProfileData(forceRefresh = false, signal = null) {
    if (cachedData && !forceRefresh) return cachedData;
    cachedData = await JH.hostCall('get_profile', {}, signal ? { signal } : {});
    return cachedData;
  }

  function pickAdapter(ats) {
    return JH.adapters[ats] || JH.adapters.Generic;
  }

  const AI_FALLBACK_SKIP_LABEL_RE =
    /\b(leave\s+(this\s+)?(question|field|box)\s+blank|do\s+not\s+(fill|answer|complete)|automated\s+submissions?|bot\s+detection|honeypot|phone\s+extension|country\s+phone\s+code|preferred\s+name|middle\s+name|address\s+line\s*2|referred\s+by|referral|emergency\s+contact|i\s+consent|i\s+agree|electronic\s+signature|terms\s+and\s+conditions|privacy\s+policy|list\s+all\s+other\s+legal|company\s+you\s+were\s+engaged\s+with)\b|^(?:\(?optional\)?\s*)?if\s+(?:yes|so|other|applicable|"[^"]+"|you\s+(?:answered\s+yes|selected\b|were\s+referred|have\s+worked|are\s+related)|(?:the\s+)?above(?:\s+answer)?\s+(?:is|if|was)\s+yes)\b/i;

  function extractFieldOptions(rec) {
    if (rec.widget === 'select' && rec.el?.options) {
      return Array.from(rec.el.options)
        .map((o) => (o.text || '').trim())
        .filter((t) => t && !/^(select one|select|choose|please select|--)$/i.test(t))
        .slice(0, 40);
    }
    if (rec.widget === 'radio' && Array.isArray(rec.radios)) {
      return rec.radios.map((r) => JH.getOptionLabel(r)).filter(Boolean).slice(0, 20);
    }
    if (rec.widget === 'checkbox' && Array.isArray(rec.cbs)) {
      return rec.cbs.length > 1
        ? rec.cbs.map((c) => JH.getOptionLabel(c)).filter(Boolean).slice(0, 25)
        : ['Yes', 'No'];
    }
    return [];
  }

  async function runAiFallbackForUnknowns(trace, filledRecords, jobCtx, signal) {
    JH.throwIfCancelled(signal);
    const eligible = [];
    for (const rec of trace) {
      const canRetryWdPrompt =
        rec.status === 'failed' &&
        rec.widget === 'wdselect' &&
        rec.reason === 'no-wd-prompt-option' &&
        Array.isArray(rec.available) &&
        rec.available.length > 0;
      if (rec.status !== 'skipped_unknown' && !canRetryWdPrompt) continue;
      if (!rec.el || !rec.el.isConnected) continue;
      if (rec.widget === 'textarea') continue; // Long essays use ✦ Draft
      const label = String(rec.label || '').trim();
      if (label.length < 6) continue;
      if (AI_FALLBACK_SKIP_LABEL_RE.test(label)) continue;
      // Skip ungrouped individual checkboxes with short option-like labels (e.g. "Finance", "Marketing")
      if (rec.widget === 'checkbox' && (!rec.cbs || rec.cbs.length === 1) && label.split(/\s+/).length <= 3) {
        continue;
      }
      let options = extractFieldOptions(rec);
      if (rec.widget === 'wdselect') {
        if (canRetryWdPrompt) {
          options = rec.available.slice(0, 30);
        } else if (JH.peekWorkdayPromptOptions) {
          options = await JH.peekWorkdayPromptOptions(rec.el);
          JH.throwIfCancelled(signal);
        }
      }
      eligible.push({
        id: `f_${eligible.length}`,
        rec,
        item: {
          id: `f_${eligible.length}`,
          label,
          widget: rec.widget,
          options,
          required: Boolean(rec.el.required || rec.el.getAttribute('aria-required') === 'true'),
        },
      });
      if (eligible.length >= 15) break;
    }
    if (!eligible.length) return 0;

    overlay?.setStatus(
      `Autofilling: checking ${eligible.length} unknown field${eligible.length === 1 ? '' : 's'} with AI…`,
      'running'
    );

    let res;
    try {
      res = await JH.hostCall(
        'fill_unknown_fields',
        {
          fields: eligible.map((e) => e.item),
          company: jobCtx.company || '',
          role: jobCtx.role || '',
          job_description: jobCtx.jobDescription || '',
        },
        { signal }
      );
    } catch (err) {
      if (err?.isFillCancelled) throw err;
      return 0;
    }

    JH.throwIfCancelled(signal);
    const answers = res?.answers || {};
    let aiCount = 0;

    for (const { id, rec } of eligible) {
      JH.throwIfCancelled(signal);
      const answer = answers[id];
      if (typeof answer !== 'string' || !answer.trim()) continue;
      const val = answer.trim();
      let applied = { ok: false };

      if (rec.widget === 'wdselect') {
        applied = await JH.setWorkdayPromptButton(rec.el, [val], rec.label);
      } else if (rec.widget === 'select') {
        applied = JH.setNativeSelect(rec.el, [val], rec.label);
      } else if (rec.widget === 'combobox') {
        applied = await JH.setCombobox(rec.el, [val], rec.label);
      } else if (rec.widget === 'radio' && Array.isArray(rec.radios)) {
        applied = JH.setRadioGroup(rec.radios, [val], rec.label);
      } else if (rec.widget === 'checkbox' && Array.isArray(rec.cbs)) {
        applied = JH.setCheckboxGroup(rec.cbs, [val], rec.label);
      } else if (rec.widget === 'text') {
        let finalVal = val;
        if (rec.el.type === 'number') {
          const m = finalVal.match(/\d[\d,]*(?:\.\d+)?/);
          if (m) finalVal = m[0].replace(/,/g, '');
        }
        JH.setTextValue(rec.el, finalVal);
        applied = { ok: true, selectedText: finalVal };
      }

      if (applied.ok) {
        JH.highlightSuccess(rec.el, '#a855f7');
        rec.status = 'filled';
        rec.source = 'ai_fallback';
        rec.expected = applied.selectedText || val;
        rec.selected = applied.selectedText || val;
        if (rec.widget !== 'radio' && rec.widget !== 'checkbox') {
          filledRecords.push(rec);
        }
        aiCount++;
      }
    }

    return aiCount;
  }

  function stopFill() {
    const cancelledLocal = JH.cancelActiveFill();
    if (isTopFrame && document.querySelector('iframe[src]')) {
      chrome.runtime.sendMessage({
        type: 'JH_RELAY_TO_FRAMES',
        inner: { type: 'JH_IFRAME_STOP' },
      });
    }
    if (isAutofilling || cancelledLocal) {
      overlay?.setStatus('Stopping autofill…', 'warn');
    }
    return { ok: true, stopped: isAutofilling || cancelledLocal };
  }

  async function runFill(resumeVariantId) {
    if (isAutofilling) {
      return { ok: false, alreadyRunning: true, summaryText: 'Autofill is already running.' };
    }

    const signal = JH.beginFillSession();
    const jobCtx = JH.extractJobContext();
    const adapter = pickAdapter(jobCtx.ats);
    const trace = [];
    const startedAt = new Date().toISOString();

    let filledRecords = [];
    let aiFilledCount = 0;
    let wasCancelled = false;
    let unexpectedError = null;

    isAutofilling = true;
    overlay?.setAutofilling?.(true, 'Autofilling form…');
    try {
      const data = await ensureProfileData(true, signal);
      JH.throwIfCancelled(signal);
      if (!data?.profile) {
        const msg = 'No autofill.json found — run `job-hunt autofill init`.';
        overlay?.setStatus(msg, 'err');
        return { ok: false, summaryText: msg };
      }

      filledRecords = await adapter.fill({
        profile: data.profile,
        answers: data.answers || {},
        resumeVariantId: resumeVariantId || overlay?.getSelectedResumeId() || data.profile.resumes?.default,
        jobContext: jobCtx,
        trace,
      });

      JH.throwIfCancelled(signal);

      // Pass 2: automatic batched fast-LLM fallback for any remaining unresolved structured fields
      if (isTopFrame && overlay?.isAiFallbackEnabled?.() !== false) {
        aiFilledCount = await runAiFallbackForUnknowns(trace, filledRecords, jobCtx, signal);
      }
    } catch (err) {
      if (err?.isFillCancelled) {
        wasCancelled = true;
        // Close any open dropdown/typeahead popup cleanly when cancelled mid-fill
        try {
          document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        } catch {
          /* ignore */
        }
      } else {
        unexpectedError = err;
      }
    } finally {
      JH.endFillSession(signal);
      isAutofilling = false;
      overlay?.setAutofilling?.(false);
    }

    if (unexpectedError) {
      const msg = `Autofill error: ${unexpectedError.message || unexpectedError}`;
      overlay?.setStatus(msg, 'err');
      return { ok: false, summaryText: msg };
    }

    // 300ms post-fill read-back verification (skip wait when user explicitly stopped)
    const stickFailures = wasCancelled ? [] : await JH.verifyFilledFields(filledRecords);

    // Refresh inline AI draft buttons on any newly revealed/visible open questions
    const openQs = JH.scanAndInjectInlineDraftButtons(() => JH.extractJobContext());
    overlay?.setOpenQuestionCount(openQs.length);
    if (jobCtx.ats === 'Workday' && JH.adapters.Workday?.getNextUnusedSkill) {
      overlay?.setNextSkill(JH.adapters.Workday.getNextUnusedSkill());
    }

    // Strip DOM references before serializing trace to disk
    const serializableTrace = trace.map(({ el, radios, cbs, ...rest }) => rest);
    const filledCount = serializableTrace.filter((t) => t.status === 'filled').length;
    const failedCount = serializableTrace.filter((t) => t.status === 'failed' || t.status === 'failed_to_stick' || t.status === 'error').length;
    const skippedCount = serializableTrace.filter((t) => t.status === 'skipped_unknown').length;

    const tracePayload = {
      started_at: startedAt,
      finished_at: new Date().toISOString(),
      ats: jobCtx.ats,
      adapter: adapter.name,
      url: jobCtx.url,
      company: jobCtx.company,
      role: jobCtx.role,
      frame: isTopFrame ? 'top' : 'iframe',
      summary: {
        filled: filledCount,
        ai_filled: aiFilledCount,
        failed: failedCount,
        failed_to_stick: stickFailures.length,
        skipped_unknown: skippedCount,
        open_questions_visible: openQs.length,
        cancelled: wasCancelled,
      },
      fields: serializableTrace,
      console_errors: JH.getRecentErrors(),
    };
    lastTrace = tracePayload;

    // Persist routine fill trace automatically (TTL-pruned on host side)
    JH.hostCall('save_trace_log', tracePayload).catch(() => {});

    // If top frame hosts an embedded ATS iframe (e.g., iCIMS / Greenhouse iframe), also relay fill into frames
    if (!wasCancelled && isTopFrame && filledCount === 0 && document.querySelector('iframe[src]')) {
      chrome.runtime.sendMessage({
        type: 'JH_RELAY_TO_FRAMES',
        inner: { type: 'JH_IFRAME_FILL', payload: { resumeVariantId } },
      });
    }

    if (wasCancelled) {
      const summaryText = `Stopped — filled ${filledCount} field${filledCount === 1 ? '' : 's'} before stopping.`;
      overlay?.setTraceDetails?.(serializableTrace);
      overlay?.setStatus(summaryText, 'warn');
      return { ok: true, cancelled: true, summaryText, trace: tracePayload };
    }

    const summaryText = `Filled ${filledCount}${aiFilledCount ? ` (${aiFilledCount} AI)` : ''} · Skipped ${skippedCount} · Failed ${failedCount}${
      openQs.length ? ` · ${openQs.length} open Q${openQs.length === 1 ? '' : 's'}` : ''
    }`;
    overlay?.setTraceDetails?.(serializableTrace);
    overlay?.setStatus(summaryText, failedCount > 0 ? 'err' : 'ok');
    return { ok: true, summaryText, trace: tracePayload };
  }

  async function runDraftAll() {
    try {
      const res = await JH.draftAllVisibleOpenQuestions(() => JH.extractJobContext());
      overlay?.setStatus(res.message, res.drafted > 0 ? 'ok' : '');
      return { ok: true, summaryText: res.message, ...res };
    } catch (err) {
      const msg = `AI draft failed: ${err.message}`;
      overlay?.setStatus(msg, 'err');
      return { ok: false, summaryText: msg };
    }
  }

  async function runLogApplied() {
    const ctx = JH.extractJobContext();
    try {
      const res = await JH.hostCall('log_application', {
        company: ctx.company,
        role: ctx.role,
        location: ctx.location,
        job_url: ctx.url,
        ats: ctx.ats,
        status: 'Applied',
      });
      const msg =
        res.action === 'created'
          ? `Logged Applied (${res.marked_postings_applied} posting marked)`
          : res.action === 'updated'
            ? 'Updated existing application row'
            : 'Already logged in applications.csv';
      overlay?.setTrackerStatus({ already_applied: true });
      overlay?.setStatus(msg, 'ok');
      return { ok: true, summaryText: msg, data: res };
    } catch (err) {
      const msg = `Log failed: ${err.message}`;
      overlay?.setStatus(msg, 'err');
      return { ok: false, summaryText: msg };
    }
  }

  async function runCaptureBug() {
    const ctx = JH.extractJobContext();
    try {
      const payload = {
        captured_at: new Date().toISOString(),
        ats: ctx.ats,
        url: ctx.url,
        company: ctx.company,
        role: ctx.role,
        step: ctx.ats === 'Workday' ? (JH.adapters.Workday?.detectStep?.() || null) : null,
        workday_gaps: ctx.ats === 'Workday' ? JH.adapters.Workday?.readValidationGaps?.() : [],
        last_trace: lastTrace,
        console_errors: JH.getRecentErrors(),
        sanitized_html: JH.captureSanitizedFormHtml(),
      };
      const res = await JH.hostCall('save_bug_report', payload);
      const shortName = String(res.path || '').split('/').pop() || 'saved';
      const msg = `Bug snapshot saved: ${shortName}`;
      overlay?.setStatus(msg, 'ok');
      return { ok: true, summaryText: msg, data: res };
    } catch (err) {
      const msg = `Capture failed: ${err.message}`;
      overlay?.setStatus(msg, 'err');
      return { ok: false, summaryText: msg };
    }
  }

  function isInsideAuthForm(el) {
    const scope = el?.closest?.(
      'form, [role="dialog"], [data-automation-id*="signIn" i], [data-automation-id*="createAccount" i]'
    );
    if (scope?.querySelector('input[type="password"]')) return true;
    // Workday auth modals sometimes place password inputs outside the immediate form element
    return Array.from(document.querySelectorAll('input[type="password"]')).some((p) => JH.isVisible(p));
  }

  const NON_REUSABLE_MEMORY_RE =
    /\b(divisions?|affiliates?|subsidiaries|parent\s+company|i\s+consent|consent\s+to|terms\s+and\s+conditions|privacy\s+(policy|notice)|acknowledge\s+that|agree\s+to\s+the)\b/i;

  function isCompanySpecificOrNonReusable(el, rawLabel) {
    if (!rawLabel) return true;
    if (NON_REUSABLE_MEMORY_RE.test(rawLabel)) return true;
    const idName = `${el.id || ''} ${el.name || ''}`;
    if (/workexperience|education-\d+|roledescription/i.test(idName)) return true;
    if (el.closest('[data-automation-id="workExperienceSection"], [data-automation-id="educationSection"]')) {
      return true;
    }
    const company = (JH.extractJobContext()?.company || '').trim();
    if (company.length >= 3) {
      const compRe = new RegExp(`\\b${JH.escapeRegex(company)}\\b`, 'i');
      if (compRe.test(rawLabel)) return true;
    }
    return false;
  }

  function wireAnswerMemoryCapture() {
    document.addEventListener(
      'change',
      (ev) => {
        if (isAutofilling) return;
        const el = ev.target;
        if (!el || !el.isConnected || el.closest('#jh-autofill-root, [data-jh-ui="true"]')) return;
        if (el.closest('[data-automation-id="activeListContainer"], [data-automation-id="promptPopup"], [role="listbox"]')) return;
        if (!['INPUT', 'SELECT'].includes(el.tagName)) return;
        if (['file', 'hidden', 'password', 'submit', 'button'].includes(el.type)) return;
        if (isInsideAuthForm(el)) return;

        const info = JH.buildFieldInfo(el);
        if (!info.rawLabel || info.rawLabel.length < 8) return;
        if (JH.mapSemanticKey(info)) return; // Already handled by standard profile rules
        if (isCompanySpecificOrNonReusable(el, info.rawLabel)) return;

        let val = '';
        if (el.tagName === 'SELECT') {
          val = el.options?.[el.selectedIndex]?.text?.trim() || '';
        } else if (el.type === 'radio') {
          if (!el.checked) return;
          val = JH.getOptionLabel(el);
        } else if (el.type === 'checkbox') {
          val = el.checked ? 'Yes' : 'No';
        } else {
          val = (el.value || '').trim();
        }

        if (!val || val.length > 160) return;
        if (cachedData?.answers?.[JH.normalizeText(info.rawLabel)]?.answer === val) return;
        overlay?.offerSaveMemory(info.rawLabel, val);
      },
      true
    );
  }

  const NON_SUBMIT_BTN_RE =
    /\b(create\s+account|sign\s*in|sign\s*up|log\s*in|register|verify|resend|forgot|reset|password|save\s+and\s+continue|save\s+&\s+continue|continue|next|previous|back|cancel|close|search|filter|add|remove|delete|upload|apply\s+manually|autofill\s+with|use\s+my\s+last|apply\s+with|apply\s+now)\b/i;
  const AUTH_ATTR_RE =
    /signin|sign[-_]?in|createaccount|create[-_]?account|signup|sign[-_]?up|login|register|password|auth|forgot|verify/i;
  const POSITIVE_SUBMIT_RE =
    /\b(submit(\s+(my\s+)?(application|form))?|send\s+(my\s+)?application|complete\s+(my\s+)?application|finish\s+(my\s+)?application)\b|^\s*apply\s*$/i;
  const WORKDAY_NON_FINAL_STEP_RE =
    /\b(my\s+information|my\s+experience|application\s+questions|voluntary\s+disclosures|self\s+identify|autofill\s+with\s+resume|sign\s*in|create\s+account)\b/i;

  function isFinalApplicationSubmitButton(btn, ctx) {
    if (!btn || btn.closest('#jh-autofill-root, [data-jh-ui="true"]')) return false;
    if (isInsideAuthForm(btn)) return false;

    const text = (JH.txt(btn) || btn.value || btn.getAttribute('aria-label') || '').trim();
    const daid = btn.getAttribute('data-automation-id') || '';
    const attrHay = `${daid} ${btn.id || ''} ${btn.name || ''}`;

    if (NON_SUBMIT_BTN_RE.test(text) || AUTH_ATTR_RE.test(attrHay)) return false;

    if (ctx.ats === 'Workday') {
      const step = JH.adapters.Workday?.detectStep?.() || '';
      if (WORKDAY_NON_FINAL_STEP_RE.test(step) && !/\breview\b/i.test(step)) return false;
      return /^\s*submit(\s+(my\s+)?application)?\s*$/i.test(text) || /^submitbutton$/i.test(daid);
    }

    if (POSITIVE_SUBMIT_RE.test(text)) return true;
    if (btn.type === 'submit' && !text && JH.hasApplicationForm()) return true;
    return false;
  }

  function wireSubmitDetection() {
    // Watch for clicks on Submit Application buttons (we NEVER click them; we only notice when the USER clicks them)
    document.addEventListener(
      'click',
      (ev) => {
        const btn = ev.target?.closest?.('button, input[type="submit"]');
        if (!btn) return;
        const ctx = JH.extractJobContext();
        if (isFinalApplicationSubmitButton(btn, ctx)) {
          setTimeout(() => overlay?.showSubmitToast(ctx.company, ctx.role), 900);
        }
      },
      true
    );
  }

  async function initTopFrame() {
    // Let SSR React apps (e.g. job-boards.greenhouse.io Remix, Eightfold) finish hydrating before injecting DOM nodes.
    await JH.sleep(500);
    if (!JH.isJobApplicationPage()) {
      // On career/job portals (Generic), watch lazily for SPA navigation or "Apply" drawer rendering the form
      if (JH.detectAts() !== 'Generic') return;
      let ready = false;
      for (const delay of [1000, 1500, 2000]) {
        await JH.sleep(delay);
        if (JH.isJobApplicationPage()) {
          ready = true;
          break;
        }
      }
      if (!ready) {
        let lazyTimer = null;
        const lazyObs = new MutationObserver(() => {
          if (dismissed || overlay) {
            lazyObs.disconnect();
            return;
          }
          clearTimeout(lazyTimer);
          lazyTimer = setTimeout(() => {
            if (dismissed || overlay) {
              lazyObs.disconnect();
              return;
            }
            if (JH.isJobApplicationPage()) {
              lazyObs.disconnect();
              initTopFrame();
            }
          }, 900);
        });
        lazyObs.observe(document.documentElement, { childList: true, subtree: true });
        return;
      }
    }

    const ctx = JH.extractJobContext();
    overlay = JH.createOverlay({
      onFill: runFill,
      onStop: stopFill,
      onDraftAll: runDraftAll,
      onLogApplied: runLogApplied,
      onCaptureBug: runCaptureBug,
      onAddNextSkill: async () => {
        const data = await ensureProfileData(false);
        isAutofilling = true;
        let res;
        try {
          res = await JH.adapters.Workday?.addNextSkill?.(data?.profile, JH.extractJobContext());
        } finally {
          isAutofilling = false;
        }
        if (res?.ok) {
          overlay.setStatus(`Added skill: ${res.added}`, 'ok');
          overlay.setNextSkill(res.nextSkill || null);
        } else {
          overlay.setStatus(res?.reason || 'No more skills to add', '');
          overlay.setNextSkill(null);
        }
      },
      onSaveMemory: async ({ question, answer }) => {
        try {
          await JH.hostCall('save_answer', { question, answer, ats: ctx.ats });
          cachedData = null; // refresh on next fill
          overlay.setStatus('Saved to Answer Memory.', 'ok');
        } catch (err) {
          overlay.setStatus(`Save failed: ${err.message}`, 'err');
        }
      },
      onClose: () => {
        if (isAutofilling) stopFill();
        dismissed = true;
        overlay = null;
        clearTimeout(mutationTimer);
        mutationObserver?.disconnect();
        mutationObserver = null;
        document.querySelectorAll('[data-jh-draft-bar]').forEach((bar) => bar.remove());
        document.querySelectorAll('[data-jh-draft-attached], [data-jh-qid]').forEach((el) => {
          delete el.dataset.jhDraftAttached;
        });
      },
    });
    overlay.setAts(ctx.ats);

    // Load profile & tracker status in parallel
    try {
      const [data, lookup] = await Promise.all([
        ensureProfileData(true),
        JH.hostCall('lookup_job', {
          url: ctx.url,
          company: ctx.company,
          title: ctx.role,
        }).catch(() => null),
      ]);
      if (dismissed || !overlay) return;
      overlay.setTrackerStatus(lookup);
      if (data?.profile?.resumes?.variants?.length) {
        const suggested = JH.suggestResumeVariant(data.profile, ctx);
        overlay.setResumes(data.profile.resumes.variants, suggested, suggested);
      }
    } catch (err) {
      if (dismissed || !overlay) return;
      overlay.setTrackerStatus(null);
      overlay.setStatus(`Native host offline (${err.message})`, 'err');
    }

    if (dismissed || !overlay) return;

    // Scan for open-ended questions & inject inline ✦ Draft buttons
    const openQs = JH.scanAndInjectInlineDraftButtons(() => JH.extractJobContext());
    overlay.setOpenQuestionCount(openQs.length);

    if (JH.detectConfirmationScreen()) {
      overlay.showSubmitToast(ctx.company, ctx.role);
    }

    wireAnswerMemoryCapture();
    wireSubmitDetection();

    // Watch SPA step changes (Workday, Ashby, Greenhouse React) AND self-heal if React hydration detaches overlay
    mutationObserver = new MutationObserver(() => {
      if (dismissed) return;
      if (overlay?.host && !overlay.host.isConnected && document.documentElement) {
        document.documentElement.appendChild(overlay.host);
      }
      clearTimeout(mutationTimer);
      mutationTimer = setTimeout(() => {
        if (dismissed) return;
        if (overlay?.host && !overlay.host.isConnected && document.documentElement) {
          document.documentElement.appendChild(overlay.host);
        }
        const qs = JH.scanAndInjectInlineDraftButtons(() => JH.extractJobContext());
        overlay?.setOpenQuestionCount(qs.length);
        if (location.href !== lastUrl) {
          lastUrl = location.href;
          if (JH.detectConfirmationScreen()) {
            const c = JH.extractJobContext();
            overlay?.showSubmitToast(c.company, c.role);
          }
        }
      }, 450);
    });
    mutationObserver.observe(document.documentElement, { childList: true, subtree: true });
  }

  // Handle commands from toolbar popup or top-frame relay into child iframes
  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (!msg || typeof msg !== 'object') return false;

    if (msg.type === 'JH_CMD_FILL' && isTopFrame) {
      runFill(msg.payload?.resumeVariantId).then(sendResponse);
      return true;
    }
    if (msg.type === 'JH_CMD_STOP' && isTopFrame) {
      sendResponse(stopFill());
      return false;
    }
    if (msg.type === 'JH_IFRAME_FILL' && !isTopFrame) {
      if (JH.hasApplicationForm()) {
        runFill(msg.payload?.resumeVariantId).then(sendResponse);
        return true;
      }
      return false;
    }
    if (msg.type === 'JH_IFRAME_STOP' && !isTopFrame) {
      sendResponse({ ok: true, stopped: JH.cancelActiveFill() });
      return false;
    }
    if (msg.type === 'JH_CMD_DRAFT_ALL' && isTopFrame) {
      runDraftAll().then(sendResponse);
      return true;
    }
    if (msg.type === 'JH_CMD_LOG_APP' && isTopFrame) {
      runLogApplied().then(sendResponse);
      return true;
    }
    if (msg.type === 'JH_CMD_CAPTURE_BUG' && isTopFrame) {
      runCaptureBug().then(sendResponse);
      return true;
    }
    if (msg.type === 'JH_PING_PAGE' && isTopFrame) {
      sendResponse({
        ok: true,
        ats: JH.detectAts(),
        context: JH.extractJobContext(),
        isAutofilling,
        statusText: overlay?.getStatusText?.() || '',
      });
      return false;
    }
    return false;
  });

  if (isTopFrame) {
    initTopFrame();
  } else if (JH.isJobApplicationPage() && JH.hasApplicationForm()) {
    // In embedded ATS iframes (e.g. iCIMS), inject inline Draft buttons for open questions too
    setTimeout(() => JH.scanAndInjectInlineDraftButtons(() => JH.extractJobContext()), 500);
  }
})();
