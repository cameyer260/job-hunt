// Background Service Worker (Manifest V3)
// Per-request Chrome Native Messaging client: spawns `job-hunt native-host` on demand
// via `chrome.runtime.sendNativeMessage`, receives a single JSON response, and Chrome
// immediately closes stdin so the Rust process exits cleanly (never leaves a daemon running).

const NATIVE_HOST_NAME = 'com.job_hunt.native_host';

/**
 * Send one request to `job-hunt native-host` (or optional localhost test bridge during Playwright tests).
 */
async function callHost(action, payload = {}) {
  const reqId = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  const message = { id: reqId, action, payload };

  // Test-only bridge override (strictly 127.0.0.1 / localhost) for Playwright automated suites.
  const stored = await chrome.storage.local.get(['jhTestBridgeUrl']).catch(() => ({}));
  const bridgeUrl = stored?.jhTestBridgeUrl;
  if (
    typeof bridgeUrl === 'string' &&
    /^http:\/\/(127\.0\.0\.1|localhost):\d+\b/.test(bridgeUrl)
  ) {
    const resp = await fetch(bridgeUrl, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(message),
    });
    if (!resp.ok) {
      throw new Error(`Test bridge HTTP ${resp.status}`);
    }
    const json = await resp.json();
    if (!json.ok) {
      throw new Error(json.error || `Host error on ${action}`);
    }
    return json.data;
  }

  return new Promise((resolve, reject) => {
    chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, message, (response) => {
      if (chrome.runtime.lastError) {
        reject(new Error(chrome.runtime.lastError.message || 'Native host unreachable'));
        return;
      }
      if (!response) {
        reject(new Error(`Empty response from native host (${action})`));
        return;
      }
      if (!response.ok) {
        reject(new Error(response.error || `Native host error (${action})`));
        return;
      }
      resolve(response.data);
    });
  });
}

// Relay messages from content scripts and popup
chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || typeof msg !== 'object') return false;

  // Broadcast fill/draft commands from top frame to child iframes in the same tab (iCIMS, embedded Greenhouse/Ashby)
  if (msg.type === 'JH_RELAY_TO_FRAMES') {
    const tabId = sender.tab?.id;
    if (typeof tabId !== 'number') {
      sendResponse({ ok: false, error: 'No active tab for frame relay' });
      return false;
    }
    chrome.tabs.sendMessage(tabId, msg.inner, (res) => {
      if (chrome.runtime.lastError) {
        sendResponse({ ok: false, error: chrome.runtime.lastError.message });
      } else {
        sendResponse({ ok: true, data: res });
      }
    });
    return true;
  }

  if (msg.type === 'JH_HOST_CALL') {
    callHost(msg.action, msg.payload || {})
      .then((data) => sendResponse({ ok: true, data }))
      .catch((err) => sendResponse({ ok: false, error: String(err?.message || err) }));
    return true;
  }

  // Trigger content script action in the active tab from the toolbar popup
  if (msg.type === 'JH_TAB_ACTION') {
    chrome.tabs.query({ active: true, currentWindow: true }, (tabs) => {
      const tab = tabs?.[0];
      if (!tab?.id) {
        sendResponse({ ok: false, error: 'No active tab found' });
        return;
      }
      chrome.tabs.sendMessage(tab.id, { type: msg.command, payload: msg.payload || {} }, (res) => {
        if (chrome.runtime.lastError) {
          sendResponse({
            ok: false,
            error: 'Content script not active on this page (refresh the tab or open a job application).',
          });
        } else {
          sendResponse(res || { ok: true });
        }
      });
    });
    return true;
  }

  return false;
});
