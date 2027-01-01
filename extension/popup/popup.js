function hostCall(action, payload = {}) {
  return new Promise((resolve, reject) => {
    chrome.runtime.sendMessage({ type: 'JH_HOST_CALL', action, payload }, (res) => {
      if (chrome.runtime.lastError) return reject(new Error(chrome.runtime.lastError.message));
      if (!res || !res.ok) return reject(new Error(res?.error || `Host call failed: ${action}`));
      resolve(res.data);
    });
  });
}

function tabAction(command, payload = {}) {
  return new Promise((resolve, reject) => {
    chrome.runtime.sendMessage({ type: 'JH_TAB_ACTION', command, payload }, (res) => {
      if (chrome.runtime.lastError) return reject(new Error(chrome.runtime.lastError.message));
      if (res && res.ok === false) return reject(new Error(res.error || 'Tab action failed'));
      resolve(res);
    });
  });
}

const hostBadge = document.getElementById('hostBadge');
const hostMeta = document.getElementById('hostMeta');
const btnFill = document.getElementById('btnFill');
const btnStop = document.getElementById('btnStop');
const btnDraftAll = document.getElementById('btnDraftAll');
const actionStatus = document.getElementById('actionStatus');
const aiHarness = document.getElementById('aiHarness');
const aiEffort = document.getElementById('aiEffort');
const aiModel = document.getElementById('aiModel');
const aiStatus = document.getElementById('aiStatus');
const answerCount = document.getElementById('answerCount');
const answerList = document.getElementById('answerList');
const logList = document.getElementById('logList');

function setActionStatus(text, tone = '') {
  actionStatus.textContent = text;
  actionStatus.className = `status-msg ${tone}`.trim();
}

function setPopupAutofilling(active, message = '') {
  if (active) {
    btnFill.style.display = 'none';
    btnFill.disabled = true;
    btnStop.style.display = 'block';
    btnStop.disabled = false;
    btnStop.textContent = '■ Stop Autofill';
    btnDraftAll.disabled = true;
    if (message) setActionStatus(message, 'running');
  } else {
    btnStop.style.display = 'none';
    btnStop.disabled = false;
    btnStop.textContent = '■ Stop Autofill';
    btnFill.style.display = 'block';
    btnFill.disabled = false;
    btnDraftAll.disabled = false;
  }
}

async function syncTabFillState(showIdleStatus = false) {
  try {
    const ping = await tabAction('JH_PING_PAGE');
    if (ping?.isAutofilling) {
      setPopupAutofilling(true, ping.statusText || 'Autofilling page…');
    } else {
      setPopupAutofilling(false);
      if (showIdleStatus && ping?.statusText) {
        setActionStatus(ping.statusText, ping.statusText.startsWith('Stopped') ? 'warn' : '');
      }
    }
  } catch {
    setPopupAutofilling(false);
  }
}

async function loadState() {
  try {
    const ping = await hostCall('ping');
    hostBadge.textContent = ping.has_profile ? 'Connected' : 'No Profile';
    hostBadge.className = `badge ${ping.has_profile ? 'ok' : 'err'}`;
    hostMeta.textContent = `v${ping.version} · ${ping.data_dir}`;

    const data = await hostCall('get_profile');
    const ai = data.ai_autofill || {};
    if (ai.harness) aiHarness.value = ai.harness;
    aiModel.value = ai.model || '';
    aiEffort.value = ai.effort ?? 'low';

    renderAnswers(data.answers || {});
    await loadLogs();
    await syncTabFillState();
  } catch (err) {
    hostBadge.textContent = 'Offline';
    hostBadge.className = 'badge err';
    hostMeta.textContent = `${err.message} — run \`job-hunt extension install\``;
  }
}

function renderAnswers(answers) {
  const entries = Object.entries(answers);
  answerCount.textContent = String(entries.length);
  if (!entries.length) {
    answerList.className = 'scroll-list empty';
    answerList.textContent = 'Saved custom-question answers appear here.';
    return;
  }
  answerList.className = 'scroll-list';
  answerList.innerHTML = '';
  for (const [key, item] of entries) {
    const div = document.createElement('div');
    div.className = 'list-item';
    const info = document.createElement('div');
    const q = document.createElement('div');
    q.className = 'q';
    q.textContent = item.question || key;
    const m = document.createElement('div');
    m.className = 'meta';
    m.textContent = `${item.answer} (${item.ats || 'Any'})`;
    info.append(q, m);

    const del = document.createElement('button');
    del.className = 'del-btn';
    del.title = 'Delete saved answer';
    del.textContent = '×';
    del.addEventListener('click', async () => {
      await hostCall('delete_answer', { key });
      const fresh = await hostCall('get_profile');
      renderAnswers(fresh.answers || {});
    });

    div.append(info, del);
    answerList.append(div);
  }
}

async function loadLogs() {
  try {
    const res = await hostCall('list_logs', { limit: 10 });
    const entries = res.entries || [];
    if (!entries.length) {
      logList.className = 'scroll-list empty';
      logList.textContent = 'No fill traces or bug captures yet.';
      return;
    }
    logList.className = 'scroll-list';
    logList.innerHTML = '';
    for (const e of entries) {
      const div = document.createElement('div');
      div.className = 'list-item';
      const body = document.createElement('div');
      const top = document.createElement('div');
      top.className = 'q';
      const tag = document.createElement('span');
      tag.className = e.kind === 'bug' ? 'tag-bug' : 'tag-trace';
      tag.textContent = e.kind === 'bug' ? '[BUG] ' : '[TRACE] ';
      top.append(tag, document.createTextNode(`${e.ats || '?'} · ${e.company || 'page'}`));
      const meta = document.createElement('div');
      meta.className = 'meta';
      const counts =
        e.filled_count != null ? `filled:${e.filled_count} failed:${e.failed_count ?? 0} · ` : '';
      meta.textContent = `${counts}${e.filename}`;
      body.append(top, meta);
      div.append(body);
      logList.append(div);
    }
  } catch (err) {
    logList.className = 'scroll-list empty';
    logList.textContent = `Could not load logs: ${err.message}`;
  }
}

btnFill.addEventListener('click', async () => {
  setPopupAutofilling(true, 'Autofilling page…');
  try {
    const res = await tabAction('JH_CMD_FILL');
    setActionStatus(res?.summaryText || 'Fill finished.', res?.cancelled ? 'warn' : '');
  } catch (err) {
    setActionStatus(err.message);
  } finally {
    setPopupAutofilling(false);
  }
});

btnStop.addEventListener('click', async () => {
  btnStop.disabled = true;
  btnStop.textContent = 'Stopping…';
  setActionStatus('Stopping autofill…', 'warn');
  try {
    await tabAction('JH_CMD_STOP');
    // Poll briefly in case popup opened mid-fill without holding the JH_CMD_FILL promise
    setTimeout(() => syncTabFillState(true), 300);
  } catch (err) {
    setActionStatus(err.message);
    setPopupAutofilling(false);
  }
});

btnDraftAll.addEventListener('click', async () => {
  setActionStatus('Drafting visible open questions…', 'running');
  try {
    const res = await tabAction('JH_CMD_DRAFT_ALL');
    setActionStatus(res?.summaryText || 'Drafting finished.');
  } catch (err) {
    setActionStatus(err.message);
  }
});

document.getElementById('btnLogApp').addEventListener('click', async () => {
  setActionStatus('Logging application…');
  try {
    const res = await tabAction('JH_CMD_LOG_APP');
    setActionStatus(res?.summaryText || 'Logged to applications.csv.');
  } catch (err) {
    setActionStatus(err.message);
  }
});

document.getElementById('btnCaptureBug').addEventListener('click', async () => {
  setActionStatus('Capturing sanitized form snapshot…');
  try {
    const res = await tabAction('JH_CMD_CAPTURE_BUG');
    setActionStatus(res?.summaryText || 'Bug snapshot saved.');
    await loadLogs();
  } catch (err) {
    setActionStatus(err.message);
  }
});

document.getElementById('btnSaveAi').addEventListener('click', async () => {
  aiStatus.textContent = 'Saving…';
  try {
    await hostCall('set_ai_config', {
      harness: aiHarness.value,
      model: aiModel.value.trim(),
      effort: aiEffort.value,
    });
    aiStatus.textContent = 'Saved to config.toml';
  } catch (err) {
    aiStatus.textContent = err.message;
  }
});

document.getElementById('btnRefreshLogs').addEventListener('click', loadLogs);

loadState();
