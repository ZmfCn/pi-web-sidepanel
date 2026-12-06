import {allowedTarget, extractPage} from './read-page.js';
import {ADDRESS_KEY, effectiveAddress, normalizeAddress} from './address.mjs';

const HOST = 'io.browser_chat_sidepanel.browser';
const VERSION = 1;
const status = document.getElementById('status');
const lastRead = document.getElementById('last-read');
const errors = {
  SERVICE_UNAVAILABLE: 'Start the local service: browser-chatd serve',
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
let panelAddress;
let addressRevision = 0;

const addressForm = document.getElementById('address-form');
const addressInput = document.getElementById('address');
const addressError = document.getElementById('address-error');
const addressSettings = document.getElementById('address-settings');
const openInTab = document.getElementById('open-in-tab');
const website = document.querySelector('iframe');

function showAddressError(message) {
  addressError.textContent = message;
  addressError.hidden = !message;
}

function applyAddress(value) {
  const address = effectiveAddress(value);
  addressInput.value = address ?? '';
  openInTab.hidden = !address;
  if (address) openInTab.href = address;
  else openInTab.removeAttribute('href');
  if (panelAddress !== address) {
    // A configuration change also invalidates a page read already in progress.
    windowEpoch++;
    panelAddress = address;
    website.hidden = !address;
    if (address) website.src = address;
    else website.removeAttribute('src');
  }
  if (!address) addressSettings.open = true;
}

async function saveAddress(value, clear = false) {
  const address = clear ? null : normalizeAddress(value);
  if (!clear && !address) {
    showAddressError('Enter a valid HTTP or HTTPS URL without a username or password.');
    return;
  }
  const buttons = addressForm.querySelectorAll('button');
  buttons.forEach(button => { button.disabled = true; });
  const revisionBeforeSave = addressRevision;
  try {
    if (clear) await chrome.storage.local.remove(ADDRESS_KEY);
    else await chrome.storage.local.set({[ADDRESS_KEY]: address});
    // A newer storage change from another panel must not be overwritten.
    if (addressRevision === revisionBeforeSave) applyAddress(address);
    showAddressError('');
    addressSettings.open = !panelAddress;
  } catch {
    showAddressError('Could not save the address. Please try again.');
  } finally {
    buttons.forEach(button => { button.disabled = false; });
  }
}

addressForm.addEventListener('submit', event => {
  event.preventDefault();
  void saveAddress(addressInput.value);
});
document.getElementById('address-reset').addEventListener('click', () => { void saveAddress('', true); });
chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== 'local' || !(ADDRESS_KEY in changes)) return;
  addressRevision++;
  applyAddress(changes[ADDRESS_KEY].newValue);
  showAddressError('');
});

// Register the listener first so a simultaneous change cannot be overwritten
// by an older async storage.get result.
const initialRevision = addressRevision;
try {
  const stored = await chrome.storage.local.get(ADDRESS_KEY);
  if (addressRevision === initialRevision) applyAddress(stored[ADDRESS_KEY]);
} catch {
  if (addressRevision === initialRevision) applyAddress(null);
  showAddressError('Could not load the saved address. Please try again.');
  addressSettings.open = true;
}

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
    if (!allowedTarget(tab.url, panelAddress)) return failure('RESTRICTED_PAGE');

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
    status.textContent = errors[reason] ?? (missing ? 'Native Host missing. Run browser-chatd install-native-host.' : 'Browser bridge disconnected. Retrying…');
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
