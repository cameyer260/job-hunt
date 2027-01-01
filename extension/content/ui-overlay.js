// Isolated Shadow DOM top-right floating panel for Job Hunt Autofill.
// Includes: ATS & tracker badge, multi-resume selector, "Autofill Page",
// "✦ Draft All Open Questions", "Log Applied", "Capture Bug", trace peek,
// Answer Memory quick-save bar, and post-submit confirmation toast.
(() => {
  const JH = (window.JH = window.JH || {});

  const PANEL_CSS = `
    :host {
      all: initial;
      position: fixed;
      top: 14px;
      right: 14px;
      z-index: 2147483646;
      pointer-events: none;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Inter, sans-serif;
      color: #e6edf3;
    }
    * { box-sizing: border-box; }
    .panel {
      pointer-events: auto;
      width: 286px;
      background: #0e1116;
      border: 1px solid #2c3543;
      border-radius: 12px;
      box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
      overflow: hidden;
      font-size: 12.5px;
      line-height: 1.4;
      transition: border-color 0.15s ease, box-shadow 0.15s ease;
    }
    .panel.autofilling {
      border-color: #3b82f6;
      box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45), 0 0 0 1px rgba(59, 130, 246, 0.45);
    }
    .panel.collapsed {
      width: auto;
      border-radius: 999px;
    }
    .hdr {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 6px;
      padding: 8px 10px;
      background: #161b22;
      border-bottom: 1px solid #2c3543;
      user-select: none;
    }
    .panel.collapsed .hdr {
      border-bottom: none;
      padding: 6px 10px;
    }
    .hdr-left {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
    }
    .hdr-actions {
      display: flex;
      align-items: center;
      gap: 4px;
      flex-shrink: 0;
    }
    .logo {
      width: 18px;
      height: 18px;
      border-radius: 5px;
      background: linear-gradient(135deg, #2563eb, #7c3aed);
      color: #fff;
      font-size: 10px;
      font-weight: 800;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      flex-shrink: 0;
    }
    .title {
      font-weight: 700;
      font-size: 12.5px;
      color: #e6edf3;
      white-space: nowrap;
    }
    .pill {
      font-size: 10px;
      font-weight: 700;
      padding: 2px 6px;
      border-radius: 999px;
      background: #1d242e;
      color: #9aa7b8;
      white-space: nowrap;
    }
    .pill.applied { background: rgba(63, 185, 80, 0.2); color: #3fb950; }
    .pill.tracked { background: rgba(88, 166, 255, 0.2); color: #58a6ff; }
    .pill.warn { background: rgba(210, 153, 34, 0.2); color: #facc15; }
    .pill.running {
      display: none;
      align-items: center;
      gap: 5px;
      background: rgba(37, 99, 235, 0.24);
      color: #93c5fd;
      border: 1px solid rgba(59, 130, 246, 0.45);
    }
    .panel.autofilling .pill.running { display: inline-flex; }
    .panel.autofilling #trackerPill { display: none; }
    .pulse-dot {
      width: 7px;
      height: 7px;
      border-radius: 50%;
      background: #60a5fa;
      flex-shrink: 0;
      animation: jhPulse 1.1s ease-in-out infinite;
    }
    @keyframes jhPulse {
      0%, 100% { opacity: 1; transform: scale(1); }
      50% { opacity: 0.35; transform: scale(0.8); }
    }
    .icon-btn {
      appearance: none;
      background: transparent;
      border: 1px solid #2c3543;
      color: #9aa7b8;
      border-radius: 6px;
      width: 22px;
      height: 22px;
      cursor: pointer;
      font-size: 12px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      padding: 0;
    }
    .icon-btn:hover { color: #e6edf3; border-color: #58a6ff; }
    .icon-btn.close:hover { color: #fca5a5; border-color: #f85149; }
    .icon-btn.hdr-stop {
      display: none;
      width: auto;
      padding: 0 7px;
      gap: 3px;
      font-size: 10.5px;
      font-weight: 700;
      background: #dc2626;
      border-color: #ef4444;
      color: #fff;
    }
    .icon-btn.hdr-stop:hover { background: #b91c1c; border-color: #f87171; color: #fff; }
    .panel.collapsed.autofilling .icon-btn.hdr-stop { display: inline-flex; }

    .body {
      padding: 10px;
      display: flex;
      flex-direction: column;
      gap: 8px;
    }
    .panel.collapsed .body { display: none; }

    .field-row {
      display: flex;
      flex-direction: column;
      gap: 3px;
    }
    .field-label {
      font-size: 10.5px;
      color: #9aa7b8;
      display: flex;
      justify-content: space-between;
    }
    select {
      width: 100%;
      background: #161b22;
      color: #e6edf3;
      border: 1px solid #2c3543;
      border-radius: 7px;
      padding: 5px 8px;
      font-size: 12px;
      font-family: inherit;
    }
    .btn {
      appearance: none;
      width: 100%;
      border: 1px solid #2c3543;
      background: #1d242e;
      color: #e6edf3;
      border-radius: 8px;
      padding: 7px 10px;
      font-weight: 600;
      font-size: 12px;
      cursor: pointer;
      font-family: inherit;
      text-align: center;
    }
    .btn:hover:not(:disabled) { border-color: #58a6ff; }
    .btn:disabled { opacity: 0.55; cursor: wait; }
    .btn.primary { background: #2563eb; border-color: #2563eb; color: #fff; }
    .btn.primary:hover:not(:disabled) { background: #1d4ed8; }
    .btn.danger { background: #dc2626; border-color: #ef4444; color: #fff; }
    .btn.danger:hover:not(:disabled) { background: #b91c1c; border-color: #f87171; }
    .btn.ai { background: #6d28d9; border-color: #7c3aed; color: #fff; }
    .btn.ai:hover:not(:disabled) { background: #5b21b6; }
    .btn.ok { background: #15803d; border-color: #16a34a; color: #fff; }
    .btn.warn { border-color: #854d0e; color: #facc15; }
    .row-2 { display: grid; grid-template-columns: 1fr 1fr; gap: 6px; }

    .status {
      font-size: 11.5px;
      color: #9aa7b8;
      background: #161b22;
      border: 1px solid #2c3543;
      border-radius: 7px;
      padding: 6px 8px;
      word-break: break-word;
      display: flex;
      align-items: center;
      gap: 6px;
    }
    .status.clickable { cursor: pointer; }
    .status.ok { border-color: rgba(63, 185, 80, 0.45); color: #86efac; }
    .status.err { border-color: rgba(248, 81, 73, 0.5); color: #fca5a5; }
    .status.warn { border-color: rgba(210, 153, 34, 0.55); color: #fde047; }
    .status.running {
      border-color: rgba(59, 130, 246, 0.6);
      background: rgba(37, 99, 235, 0.14);
      color: #bfdbfe;
      font-weight: 600;
    }
    .status.running::before {
      content: '';
      width: 7px;
      height: 7px;
      border-radius: 50%;
      background: #60a5fa;
      flex-shrink: 0;
      animation: jhPulse 1.1s ease-in-out infinite;
    }
    .trace-details {
      display: none;
      max-height: 140px;
      overflow-y: auto;
      background: #161b22;
      border: 1px solid #2c3543;
      border-radius: 7px;
      padding: 6px 8px;
      font-size: 11px;
      color: #9aa7b8;
    }
    .trace-details.show { display: block; }
    .trace-line { margin: 2px 0; }
    .trace-line.fail { color: #fca5a5; }
    .trace-line.skip { color: #cbd5e1; }
    .trace-line.ai { color: #c4b5fd; }
    .toggle-row {
      display: flex;
      align-items: center;
      gap: 6px;
      font-size: 11px;
      color: #cbd5e1;
      cursor: pointer;
      user-select: none;
    }
    .toggle-row input { accent-color: #8b5cf6; cursor: pointer; margin: 0; }

    .save-mem {
      display: none;
      background: rgba(88, 166, 255, 0.12);
      border: 1px solid rgba(88, 166, 255, 0.35);
      border-radius: 7px;
      padding: 6px 8px;
      font-size: 11px;
      gap: 6px;
      flex-direction: column;
    }
    .save-mem.show { display: flex; }
    .save-mem-q { color: #e6edf3; font-weight: 600; }

    .toast {
      pointer-events: auto;
      margin-top: 8px;
      width: 286px;
      background: #14532d;
      border: 1px solid #22c55e;
      border-radius: 10px;
      padding: 10px;
      box-shadow: 0 10px 24px rgba(0, 0, 0, 0.4);
      display: none;
      flex-direction: column;
      gap: 7px;
    }
    .toast.show { display: flex; }
    .toast-title { font-weight: 700; font-size: 12.5px; color: #ffffff; }
    .toast-sub { font-size: 11.5px; color: #dcfce7; }
  `;

  function createOverlay(handlers) {
    if (document.getElementById('jh-autofill-root')) {
      return window.__JH_OVERLAY__;
    }

    const host = document.createElement('div');
    host.id = 'jh-autofill-root';
    host.setAttribute('data-jh-ui', 'true');
    const shadow = host.attachShadow({ mode: 'open' });

    const style = document.createElement('style');
    style.textContent = PANEL_CSS;

    const wrapper = document.createElement('div');
    wrapper.innerHTML = `
      <div class="panel" id="panel">
        <div class="hdr">
          <div class="hdr-left">
            <span class="logo">JH</span>
            <span class="title" id="atsTitle">Autofill</span>
            <span class="pill" id="trackerPill">…</span>
            <span class="pill running" id="runningPill"><span class="pulse-dot"></span>Autofilling</span>
          </div>
          <div class="hdr-actions">
            <button class="icon-btn hdr-stop" id="btnHdrStop" title="Stop autofilling">■ Stop</button>
            <button class="icon-btn" id="btnToggle" title="Collapse / expand">−</button>
            <button class="icon-btn close" id="btnClose" title="Close overlay">×</button>
          </div>
        </div>
        <div class="body">
          <div class="field-row" id="resumeRow">
            <div class="field-label">
              <span>Resume</span>
              <span id="resumeHint"></span>
            </div>
            <select id="resumeSelect"></select>
          </div>
          <button class="btn primary" id="btnFill">Autofill Page</button>
          <button class="btn danger" id="btnStop" style="display:none">■ Stop Autofill</button>
          <label class="toggle-row" title="Automatically use fast AI to answer remaining unknown dropdowns, radios, and short fields">
            <input type="checkbox" id="chkAiFallback" checked />
            <span>✦ AI fallback for unknown fields</span>
          </label>
          <button class="btn ai" id="btnDraftAll">✦ Draft All Open Questions</button>
          <button class="btn" id="btnNextSkill" style="display:none">+ Next Skill</button>
          <div class="row-2">
            <button class="btn" id="btnLog">Log Applied</button>
            <button class="btn warn" id="btnBug">Capture Bug</button>
          </div>
          <div class="save-mem" id="saveMemBox">
            <div class="save-mem-q" id="saveMemText"></div>
            <div class="row-2">
              <button class="btn ok" id="btnSaveMem">Save Answer</button>
              <button class="btn" id="btnDismissMem">Dismiss</button>
            </div>
          </div>
          <div class="status" id="statusBox">Ready. Never submits automatically.</div>
          <div class="trace-details" id="traceDetails"></div>
        </div>
      </div>
      <div class="toast" id="submitToast">
        <div class="toast-title">Log as Applied in Job Hunt?</div>
        <div class="toast-sub" id="toastMeta"></div>
        <div class="row-2">
          <button class="btn ok" id="btnToastLog">Log Applied</button>
          <button class="btn" id="btnToastDismiss">Not yet</button>
        </div>
      </div>
    `;

    shadow.append(style, wrapper);
    document.documentElement.appendChild(host);

    const $ = (id) => shadow.getElementById(id);
    const panel = $('panel');
    const btnToggle = $('btnToggle');
    const btnClose = $('btnClose');
    const atsTitle = $('atsTitle');
    const trackerPill = $('trackerPill');
    const runningPill = $('runningPill');
    const btnHdrStop = $('btnHdrStop');
    const resumeSelect = $('resumeSelect');
    const resumeHint = $('resumeHint');
    const btnFill = $('btnFill');
    const btnStop = $('btnStop');
    const chkAiFallback = $('chkAiFallback');
    const btnDraftAll = $('btnDraftAll');
    const btnNextSkill = $('btnNextSkill');
    const btnLog = $('btnLog');
    const btnBug = $('btnBug');
    const statusBox = $('statusBox');
    const traceDetails = $('traceDetails');
    const saveMemBox = $('saveMemBox');
    const saveMemText = $('saveMemText');
    const submitToast = $('submitToast');
    const toastMeta = $('toastMeta');

    let pendingMemory = null;

    const aiFallbackKey = 'jh-ai-fallback-enabled';
    try {
      const savedPref = localStorage.getItem(aiFallbackKey);
      if (savedPref === '0') chkAiFallback.checked = false;
    } catch { /* ignore */ }
    chkAiFallback.addEventListener('change', () => {
      try { localStorage.setItem(aiFallbackKey, chkAiFallback.checked ? '1' : '0'); } catch { /* ignore */ }
    });

    const collapsedKey = 'jh-autofill-collapsed';
    if (sessionStorage.getItem(collapsedKey) === '1') {
      panel.classList.add('collapsed');
      btnToggle.textContent = '+';
    }

    btnToggle.addEventListener('click', () => {
      const collapsed = panel.classList.toggle('collapsed');
      btnToggle.textContent = collapsed ? '+' : '−';
      sessionStorage.setItem(collapsedKey, collapsed ? '1' : '0');
    });

    function close() {
      host.remove();
      if (window.__JH_OVERLAY__ === api) {
        window.__JH_OVERLAY__ = null;
      }
      handlers.onClose?.();
    }

    btnClose.addEventListener('click', () => {
      close();
    });

    function setAutofilling(active, statusMessage = '') {
      panel.classList.toggle('autofilling', Boolean(active));
      if (active) {
        btnFill.style.display = 'none';
        btnFill.disabled = true;
        btnStop.style.display = 'block';
        btnStop.disabled = false;
        btnStop.textContent = '■ Stop Autofill';
        btnHdrStop.disabled = false;
        btnDraftAll.disabled = true;
        if (statusMessage) setStatus(statusMessage, 'running');
      } else {
        btnStop.style.display = 'none';
        btnStop.disabled = false;
        btnStop.textContent = '■ Stop Autofill';
        btnHdrStop.disabled = false;
        btnFill.style.display = 'block';
        btnFill.disabled = false;
        btnDraftAll.disabled = false;
      }
    }

    function triggerStop() {
      btnStop.disabled = true;
      btnStop.textContent = 'Stopping…';
      btnHdrStop.disabled = true;
      setStatus('Stopping autofill…', 'warn');
      handlers.onStop?.();
    }

    btnFill.addEventListener('click', async () => {
      setAutofilling(true, 'Autofilling form…');
      try {
        await handlers.onFill(resumeSelect.value);
      } finally {
        setAutofilling(false);
      }
    });

    btnStop.addEventListener('click', triggerStop);
    btnHdrStop.addEventListener('click', triggerStop);

    btnDraftAll.addEventListener('click', async () => {
      btnDraftAll.disabled = true;
      setStatus('Drafting all visible open questions with AI…');
      try {
        await handlers.onDraftAll();
      } finally {
        btnDraftAll.disabled = false;
      }
    });

    btnNextSkill.addEventListener('click', async () => {
      if (!handlers.onAddNextSkill) return;
      btnNextSkill.disabled = true;
      try {
        await handlers.onAddNextSkill();
      } finally {
        btnNextSkill.disabled = false;
      }
    });

    btnLog.addEventListener('click', async () => {
      btnLog.disabled = true;
      setStatus('Logging to applications.csv…');
      try {
        await handlers.onLogApplied();
      } finally {
        btnLog.disabled = false;
      }
    });

    btnBug.addEventListener('click', async () => {
      btnBug.disabled = true;
      setStatus('Saving sanitized form snapshot…');
      try {
        await handlers.onCaptureBug();
      } finally {
        btnBug.disabled = false;
      }
    });

    $('btnSaveMem').addEventListener('click', async () => {
      if (!pendingMemory) return;
      await handlers.onSaveMemory(pendingMemory);
      pendingMemory = null;
      saveMemBox.classList.remove('show');
    });

    $('btnDismissMem').addEventListener('click', () => {
      pendingMemory = null;
      saveMemBox.classList.remove('show');
    });

    $('btnToastLog').addEventListener('click', async () => {
      submitToast.classList.remove('show');
      await handlers.onLogApplied();
    });

    $('btnToastDismiss').addEventListener('click', () => {
      submitToast.classList.remove('show');
    });

    statusBox.addEventListener('click', () => {
      if (traceDetails.childElementCount > 0) {
        traceDetails.classList.toggle('show');
      }
    });

    function setStatus(text, tone = '') {
      statusBox.textContent = text;
      statusBox.className = `status ${tone}${traceDetails.childElementCount > 0 ? ' clickable' : ''}`.trim();
    }

    function setTraceDetails(fields) {
      traceDetails.innerHTML = '';
      const failed = (fields || []).filter((f) => ['failed', 'failed_to_stick', 'error'].includes(f.status));
      const aiFilled = (fields || []).filter((f) => f.status === 'filled' && f.source === 'ai_fallback');
      const skipped = (fields || []).filter((f) => f.status === 'skipped_unknown');
      for (const f of aiFilled.slice(0, 8)) {
        const div = document.createElement('div');
        div.className = 'trace-line ai';
        div.textContent = `✦ AI: ${f.label || f.widget} → ${f.selected || f.expected || ''}`;
        traceDetails.appendChild(div);
      }
      for (const f of failed) {
        const div = document.createElement('div');
        div.className = 'trace-line fail';
        div.textContent = `✕ ${f.label || f.selector || 'field'}${f.reason ? ` (${f.reason})` : ''}`;
        traceDetails.appendChild(div);
      }
      for (const f of skipped.slice(0, 8)) {
        const div = document.createElement('div');
        div.className = 'trace-line skip';
        div.textContent = `· Skipped: ${f.label || f.widget}`;
        traceDetails.appendChild(div);
      }
      if (failed.length > 0 || aiFilled.length > 0) {
        traceDetails.classList.add('show');
        statusBox.classList.add('clickable');
        statusBox.title = 'Click to toggle field details';
      } else {
        traceDetails.classList.remove('show');
        if (traceDetails.childElementCount > 0) {
          statusBox.classList.add('clickable');
          statusBox.title = 'Click to view skipped fields';
        }
      }
    }

    function setAts(atsName) {
      atsTitle.textContent = atsName || 'Autofill';
    }

    function setTrackerStatus(lookup) {
      if (!lookup) {
        trackerPill.textContent = 'Offline';
        trackerPill.className = 'pill warn';
        return;
      }
      if (lookup.already_applied) {
        trackerPill.textContent = 'Applied ✓';
        trackerPill.className = 'pill applied';
        submitToast.classList.remove('show');
      } else if (lookup.matched_posting) {
        trackerPill.textContent = 'In Tracker';
        trackerPill.className = 'pill tracked';
      } else {
        trackerPill.textContent = 'Not Logged';
        trackerPill.className = 'pill';
      }
    }

    function setResumes(variants, selectedId, suggestedId) {
      resumeSelect.innerHTML = '';
      if (!variants || !variants.length) {
        $('resumeRow').style.display = 'none';
        return;
      }
      $('resumeRow').style.display = 'flex';
      for (const v of variants) {
        const opt = document.createElement('option');
        opt.value = v.id;
        opt.textContent = v.label || v.id;
        resumeSelect.appendChild(opt);
      }
      if (selectedId) resumeSelect.value = selectedId;
      resumeHint.textContent =
        suggestedId && suggestedId !== variants[0]?.id ? 'auto-matched' : '';
    }

    function setOpenQuestionCount(count) {
      btnDraftAll.textContent =
        count > 0 ? `✦ Draft All Open Questions (${count})` : '✦ Draft All Open Questions';
    }

    function setNextSkill(skillName) {
      if (skillName) {
        btnNextSkill.style.display = 'block';
        btnNextSkill.textContent = `+ Next Skill (${skillName})`;
      } else {
        btnNextSkill.style.display = 'none';
      }
    }

    function offerSaveMemory(question, answer) {
      pendingMemory = { question, answer };
      saveMemText.textContent = `Remember "${answer.slice(0, 40)}" for "${question.slice(0, 52)}"?`;
      saveMemBox.classList.add('show');
    }

    function showSubmitToast(company, role) {
      toastMeta.textContent = [company, role].filter(Boolean).join(' — ') || location.hostname;
      submitToast.classList.add('show');
    }

    const api = {
      host,
      shadow,
      close,
      setAutofilling,
      setStatus,
      getStatusText: () => statusBox.textContent || '',
      setTraceDetails,
      setAts,
      setTrackerStatus,
      setResumes,
      setOpenQuestionCount,
      setNextSkill,
      offerSaveMemory,
      showSubmitToast,
      getSelectedResumeId: () => resumeSelect.value,
      isAiFallbackEnabled: () => Boolean(chkAiFallback?.checked),
    };
    window.__JH_OVERLAY__ = api;
    return api;
  }

  JH.createOverlay = createOverlay;
})();
