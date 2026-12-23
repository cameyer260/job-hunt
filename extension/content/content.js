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
  let lastUrl = location.href;

  async function ensureProfileData(forceRefresh = false) {
    if (cachedData && !forceRefresh) return cachedData;
    cachedData = await JH.hostCall('get_profile');
    return cachedData;
  }

  function pickAdapter(ats) {
    return JH.adapters[ats] || JH.adapters.Generic;
  }

  async function runFill(resumeVariantId) {
    const data = await ensureProfileData(true);
    if (!data?.profile) {
      const msg = 'No autofill.json found — run `job-hunt autofill init`.';
      overlay?.setStatus(msg, 'err');
      return { ok: false, summaryText: msg };
    }

    const jobCtx = JH.extractJobContext();
    const adapter = pickAdapter(jobCtx.ats);
    const trace = [];
    const startedAt = new Date().toISOString();

    const filledRecords = await adapter.fill({
      profile: data.profile,
      answers: data.answers || {},
      resumeVariantId: resumeVariantId || overlay?.getSelectedResumeId() || data.profile.resumes?.default,
      jobContext: jobCtx,
      trace,
    });

    // 300ms post-fill read-back verification to detect controlled inputs that reverted
    const stickFailures = await JH.verifyFilledFields(filledRecords);

    // Refresh inline AI draft buttons on any newly revealed/visible open questions
    const openQs = JH.scanAndInjectInlineDraftButtons(() => JH.extractJobContext());
    overlay?.setOpenQuestionCount(openQs.length);
    if (jobCtx.ats === 'Workday' && JH.adapters.Workday?.getNextUnusedSkill) {
      overlay?.setNextSkill(JH.adapters.Workday.getNextUnusedSkill());
    }

    // Strip DOM references before serializing trace to disk
    const serializableTrace = trace.map(({ el, ...rest }) => rest);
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
        failed: failedCount,
        failed_to_stick: stickFailures.length,
        skipped_unknown: skippedCount,
        open_questions_visible: openQs.length,
      },
      fields: serializableTrace,
      console_errors: JH.getRecentErrors(),
    };
    lastTrace = tracePayload;

    // Persist routine fill trace automatically (TTL-pruned on host side)
    JH.hostCall('save_trace_log', tracePayload).catch(() => {});

    // If top frame hosts an embedded ATS iframe (e.g., iCIMS / Greenhouse iframe), also relay fill into frames
    if (isTopFrame && filledCount === 0 && document.querySelector('iframe[src]')) {
      chrome.runtime.sendMessage({
        type: 'JH_RELAY_TO_FRAMES',
        inner: { type: 'JH_IFRAME_FILL', payload: { resumeVariantId } },
      });
    }

    const summaryText = `Filled ${filledCount} · Skipped ${skippedCount} · Failed ${failedCount}${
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
        step: JH.adapters.Workday?.detectStep?.() || null,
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

  function wireAnswerMemoryCapture() {
    document.addEventListener(
      'change',
      (ev) => {
        const el = ev.target;
        if (!el || !el.isConnected || el.closest('#jh-autofill-root, [data-jh-ui="true"]')) return;
        if (!['INPUT', 'SELECT'].includes(el.tagName)) return;
        if (['file', 'hidden', 'password', 'submit', 'button'].includes(el.type)) return;

        const info = JH.buildFieldInfo(el);
        if (!info.rawLabel || info.rawLabel.length < 8) return;
        if (JH.mapSemanticKey(info)) return; // Already handled by standard profile rules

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

  function wireSubmitDetection() {
    // Watch for clicks on Submit Application buttons (we NEVER click them; we only notice when the USER clicks them)
    document.addEventListener(
      'click',
      (ev) => {
        const btn = ev.target?.closest?.('button, input[type="submit"]');
        if (!btn || btn.closest('#jh-autofill-root, [data-jh-ui="true"]')) return;
        const text = (JH.txt(btn) || btn.value || '').toLowerCase();
        const isSubmit =
          btn.type === 'submit' ||
          /\bsubmit\s*(my\s*)?(application|form)?\b|\bapply\s*now\b/.test(text);
        if (isSubmit && !/save and continue|next|previous|back|cancel/.test(text)) {
          const ctx = JH.extractJobContext();
          setTimeout(() => overlay?.showSubmitToast(ctx.company, ctx.role), 900);
        }
      },
      true
    );
  }

  async function initTopFrame() {
    // Let SSR React apps (e.g. job-boards.greenhouse.io Remix) finish hydrating before injecting DOM nodes.
    await JH.sleep(500);
    if (!JH.isJobApplicationPage()) return;

    const ctx = JH.extractJobContext();
    overlay = JH.createOverlay({
      onFill: runFill,
      onDraftAll: runDraftAll,
      onLogApplied: runLogApplied,
      onCaptureBug: runCaptureBug,
      onAddNextSkill: async () => {
        const data = await ensureProfileData(false);
        const res = await JH.adapters.Workday?.addNextSkill?.(data?.profile, JH.extractJobContext());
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
    if (msg.type === 'JH_IFRAME_FILL' && !isTopFrame) {
      if (JH.hasApplicationForm()) {
        runFill(msg.payload?.resumeVariantId).then(sendResponse);
        return true;
      }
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
      sendResponse({ ok: true, ats: JH.detectAts(), context: JH.extractJobContext() });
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
