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
const actionStatus = document.getElementById('actionStatus');
const aiHarness = document.getElementById('aiHarness');
const aiEffort = document.getElementById('aiEffort');
const aiModel = document.getElementById('aiModel');
const aiStatus = document.getElementById('aiStatus');
const answerCount = document.getElementById('answerCount');
const answerList = document.getElementById('answerList');
const logList = document.getElementById('logList');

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

document.getElementById('btnFill').addEventListener('click', async () => {
  actionStatus.textContent = 'Autofilling page…';
  try {
    const res = await tabAction('JH_CMD_FILL');
    actionStatus.textContent = res?.summaryText || 'Fill triggered.';
  } catch (err) {
    actionStatus.textContent = err.message;
  }
});

document.getElementById('btnDraftAll').addEventListener('click', async () => {
  actionStatus.textContent = 'Drafting visible open questions…';
  try {
    const res = await tabAction('JH_CMD_DRAFT_ALL');
    actionStatus.textContent = res?.summaryText || 'Drafting finished.';
  } catch (err) {
    actionStatus.textContent = err.message;
  }
});

document.getElementById('btnLogApp').addEventListener('click', async () => {
  actionStatus.textContent = 'Logging application…';
  try {
    const res = await tabAction('JH_CMD_LOG_APP');
    actionStatus.textContent = res?.summaryText || 'Logged to applications.csv.';
  } catch (err) {
    actionStatus.textContent = err.message;
  }
});

document.getElementById('btnCaptureBug').addEventListener('click', async () => {
  actionStatus.textContent = 'Capturing sanitized form snapshot…';
  try {
    const res = await tabAction('JH_CMD_CAPTURE_BUG');
    actionStatus.textContent = res?.summaryText || 'Bug snapshot saved.';
    await loadLogs();
  } catch (err) {
    actionStatus.textContent = err.message;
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
