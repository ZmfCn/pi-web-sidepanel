export const DEFAULT_ADDRESS = 'http://127.0.0.1:30141/';
export const ADDRESS_KEY = 'panelAddress';

// A URL is user-configured, never executable extension code. Do not persist
// basic-auth credentials; use the target site's own login instead.
export function normalizeAddress(value) {
  if (typeof value !== 'string' || !value.trim() || value.length > 4096) return null;
  try {
    const url = new URL(value.trim());
    if (!['http:', 'https:'].includes(url.protocol) || !url.hostname || url.username || url.password) return null;
    return url.href;
  } catch {
    return null;
  }
}

export function effectiveAddress(value) {
  return normalizeAddress(value) ?? DEFAULT_ADDRESS;
}

// Localhost aliases identify the same local web service even if the browser
// treats them as distinct origins. Keep them all out of page-text results.
export function sameService(first, second) {
  try {
    const a = new URL(first);
    const b = new URL(second);
    const loopback = hostname => hostname === 'localhost' || hostname.endsWith('.localhost') ||
      hostname === '[::1]' || /^127(?:\.\d{1,3}){3}$/.test(hostname);
    return a.protocol === b.protocol && a.port === b.port &&
      (a.hostname === b.hostname || (loopback(a.hostname) && loopback(b.hostname)));
  } catch {
    return false;
  }
}
