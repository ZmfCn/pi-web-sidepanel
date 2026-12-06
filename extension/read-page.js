import {DEFAULT_ADDRESS, effectiveAddress, sameService} from './address.mjs';

export function allowedTarget(value, panelAddress = DEFAULT_ADDRESS) {
  try {
    const url = new URL(value);
    return (url.protocol === 'http:' || url.protocol === 'https:') &&
      !sameService(url.href, DEFAULT_ADDRESS) && !sameService(url.href, effectiveAddress(panelAddress)) &&
      url.hostname !== 'chromewebstore.google.com' &&
      !(url.hostname === 'chrome.google.com' && /^\/webstore(?:\/|$)/.test(url.pathname));
  } catch {
    return false;
  }
}

// Chrome serializes this function into the top frame's isolated world. Keep it
// self-contained, and never pass in caller-controlled selectors or source code.
export function extractPage(operation) {
  const limit = operation === 'selection' ? 8_000 : 20_000;
  const skip = 'form,input,textarea,select,option,button,iframe,frame,script,style,noscript,template,svg,canvas,object,embed,[contenteditable],[hidden],[inert],[aria-hidden="true"]';
  const selection = operation === 'selection' ? window.getSelection() : null;
  const range = selection?.rangeCount && !selection.isCollapsed ? selection.getRangeAt(0) : null;
  const empty = {type: 'error', code: operation === 'selection' ? 'NO_SELECTION' : 'NO_TEXT'};
  if (!document.body || (operation === 'selection' && !range)) return empty;

  let count = 0;
  let visited = 0;
  let truncated = false;
  let text = '';
  let pending = '';
  function append(chunk, preserveLines) {
    for (const char of chunk) {
      if (/\s/u.test(char) && char !== '\u2028' && char !== '\u2029') {
        if (text && pending !== '\n') pending = preserveLines && char === '\n' ? '\n' : ' ';
        continue;
      }
      if (count + 1 + Number(Boolean(pending)) > limit) {
        truncated = true;
        return;
      }
      text += pending + char;
      count += 1 + Number(Boolean(pending));
      pending = '';
    }
  }
  function lineBreak() {
    if (text) pending = '\n';
  }
  function walk(node, preserveLines = false, depth = 0) {
    if (truncated) return;
    if (range && !range.intersectsNode(node)) return;
    if (++visited > 30_000 || depth > 256) { truncated = true; return; }
    if (node.nodeType === Node.TEXT_NODE) {
      const start = range?.startContainer === node ? range.startOffset : 0;
      const end = range?.endContainer === node ? range.endOffset : node.length;
      // Bound work even if the document consists of one enormous text node.
      const maxEnd = Math.min(end, start + 120_000);
      append(node.data.slice(start, maxEnd), preserveLines);
      if (maxEnd < end) truncated = true;
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE || node.matches(skip) || node.isContentEditable) return;
    const style = getComputedStyle(node);
    if (style.display === 'none' || style.visibility !== 'visible' || style.opacity === '0' || style.contentVisibility === 'hidden') return;
    if (node.localName === 'br') { lineBreak(); return; }
    const block = !style.display.startsWith('inline') && style.display !== 'contents';
    if (block) lineBreak();
    const closedDetails = node.localName === 'details' && !node.open;
    const summary = closedDetails ? [...node.children].find(child => child.localName === 'summary') : null;
    for (let child = node.firstChild; child && !truncated; child = child.nextSibling) {
      if (!closedDetails || child === summary) {
        walk(child, preserveLines || /^(pre|break-spaces)/.test(style.whiteSpace), depth + 1);
      }
    }
    if (block) lineBreak();
  }
  walk(document.body);
  if (!text) return empty;
  const url = new URL(location.href);
  url.username = '';
  url.password = '';
  url.search = '';
  url.hash = '';
  if (url.href.length > 4096) url.pathname = '/';
  return {
    type: 'page',
    page: {title: Array.from(document.title.slice(0, 1024).trim()).slice(0, 512).join(''), url: url.href, text, truncated},
  };
}
