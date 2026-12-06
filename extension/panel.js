import {allowedTarget, extractPage} from './read-page.js';

const HOST = 'io.pi_web_sidepanel.browser';
const VERSION = 1;
const status = document.getElementById('status');
const lastRead = document.getElementById('last-read');
const errors = {
  SERVICE_UNAVAILABLE: 'Start the local service: pi-browserd serve',
  PANEL_TAKEN: 'The browser bridge is already connected to another side panel.',
  PROTOCOL: 'Browser bridge version mismatch. Update the extension and binaries together.',
};

let ownerWindow;
let port;
let connected = false;
let stopped = false;
let attempt = 0;
let retry;
let readJob;
let windowEpoch = 0;

chrome.windows.onFocusChanged.addListener(() => { windowEpoch++; });
chrome.tabs.onActivated.addListener(({windowId}) => {
  if (windowId === ownerWindow) windowEpoch++;
});
chrome.tabs.onUpdated.addListener((id, change) => {
  if (id === readJob?.tab && ('url' in change || change.status === 'loading' || change.discarded)) windowEpoch++;
});
chrome.tabs.onRemoved.addListener((id) => {
  if (id === readJob?.tab) windowEpoch++;
});
chrome.tabs.onReplaced.addListener((_added, removed) => {
  if (removed === readJob?.tab) windowEpoch++;
});
chrome.tabs.onDetached.addListener((id) => {
  if (id === readJob?.tab) windowEpoch++;
});

const failure = code => ({type: 'error', code});

async function capture(job, operation) {
  const epoch = windowEpoch;
  try {
    if (!(await chrome.windows.get(ownerWindow)).focused) return failure('NOT_FOCUSED');
    const [tab] = await chrome.tabs.query({windowId: ownerWindow, active: true});
    if (!tab || tab.id === undefined) return failure('NO_TAB');
    job.tab = tab.id;
    if (tab.status === 'loading' || tab.pendingUrl || epoch !== windowEpoch || job.cancelled) return failure('PAGE_CHANGED');
    if (!allowedTarget(tab.url)) return failure('RESTRICTED_PAGE');

    const [start] = await chrome.scripting.executeScript({
      target: {tabId: tab.id},
      func: () => location.href,
    });
    if (!start?.documentId || start.result !== tab.url || epoch !== windowEpoch || job.cancelled) return failure('PAGE_CHANGED');
    const [capture] = await chrome.scripting.executeScript({
      target: {tabId: tab.id, documentIds: [start.documentId]},
      func: extractPage,
      args: [operation],
    });
    const [current] = await chrome.tabs.query({windowId: ownerWindow, active: true});
    if (current?.id !== tab.id || current.url !== tab.url || current.pendingUrl || current.status === 'loading') return failure('PAGE_CHANGED');
    // Verify the document even if navigation returns to the same URL.
    const [end] = await chrome.scripting.executeScript({
      target: {tabId: tab.id},
      func: () => location.href,
    });
    if (!(await chrome.windows.get(ownerWindow)).focused || end?.documentId !== start.documentId || end.result !== tab.url ||
        epoch !== windowEpoch || job.cancelled) return failure('PAGE_CHANGED');
    return capture?.documentId === start.documentId && capture.result ? capture.result : failure('PAGE_CHANGED');
  } catch {
    return failure(epoch !== windowEpoch || job.cancelled ? 'PAGE_CHANGED' : 'RESTRICTED_PAGE');
  }
}

function cancelRead() {
  if (readJob) readJob.cancelled = true;
  readJob = undefined;
}

function scheduleRetry() {
  if (stopped || retry !== undefined) return;
  const delay = Math.min(1000 * 2 ** attempt, 8000);
  attempt = Math.min(attempt + 1, 3);
  retry = setTimeout(() => { retry = undefined; connect(); }, delay);
}

function connect() {
  if (stopped || ownerWindow === undefined) return;
  const connection = chrome.runtime.connectNative(HOST);
  port = connection;
  let reason;
  const handshake = setTimeout(() => {
    if (port !== connection || connected) return;
    status.textContent = 'The browser bridge did not respond. Retrying…';
    connection.disconnect();
    port = undefined;
    scheduleRetry();
  }, 5000);

  connection.onDisconnect.addListener(() => {
    const message = chrome.runtime.lastError?.message;
    clearTimeout(handshake);
    if (port !== connection) return;
    connected = false;
    port = undefined;
    cancelRead();
    const missing = message?.includes('not found');
    status.textContent = errors[reason] ?? (missing ? 'Native Host missing. Run pi-browserd install-native-host.' : 'Browser bridge disconnected. Retrying…');
    scheduleRetry();
  });

  connection.onMessage.addListener(async message => {
    if (port !== connection || stopped) return;
    if (message.type === 'reply' && !connected) {
      reason = message.output?.error?.code;
      status.textContent = errors[reason] ?? 'Browser bridge is unavailable.';
      return;
    }
    if (message.type === 'ready' && !connected && message.version === VERSION) {
      clearTimeout(handshake);
      connected = true;
      attempt = 0;
      status.textContent = 'Browser bridge connected · active tab readable on request';
      return;
    }
    if (!connected) return;
    if (message.type === 'cancel' && message.id === readJob?.id) {
      cancelRead();
      return;
    }
    if (message.type !== 'read' || typeof message.id !== 'string' || !['text', 'selection'].includes(message.operation)) return;
    cancelRead();
    const job = {id: message.id, cancelled: false};
    readJob = job;
    const result = await capture(job, message.operation);
    if (readJob !== job || port !== connection || stopped) return;
    readJob = undefined;
    connection.postMessage({id: job.id, result});
    if (result.type === 'page') {
      lastRead.hidden = false;
      lastRead.textContent = `Read ${message.operation}: ${result.page.url}`;
      lastRead.title = result.page.url;
    }
  });
}

function stop() {
  stopped = true;
  connected = false;
  cancelRead();
  clearTimeout(retry);
  const old = port;
  port = undefined;
  old?.disconnect();
}
window.addEventListener('pagehide', stop);
window.addEventListener('pageshow', event => {
  if (!event.persisted) return;
  stopped = false;
  connect();
});

try {
  // An extension document opened as a regular tab is not a side panel.
  if (await chrome.tabs.getCurrent()) throw new Error('not a side panel');
  const current = await chrome.windows.getCurrent();
  if (!Number.isInteger(current.id) || current.id < 0) throw new Error('no owning window');
  ownerWindow = current.id;
  connect();
} catch {
  status.textContent = 'Open this panel from the Chrome toolbar.';
}
