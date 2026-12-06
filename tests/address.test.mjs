import {test} from 'node:test';
import assert from 'node:assert/strict';
import {ADDRESS_KEY, DEFAULT_ADDRESS, effectiveAddress, normalizeAddress, sameService} from '../extension/address.mjs';
import {allowedTarget} from '../extension/read-page.js';

test('normalizes valid configured addresses and keeps paths, queries, and fragments', () => {
  assert.equal(ADDRESS_KEY, 'panelAddress');
  assert.equal(normalizeAddress(' http://127.0.0.1:6768 '), 'http://127.0.0.1:6768/');
  assert.equal(normalizeAddress('https://EXAMPLE.com:443/app?x=1#here'), 'https://example.com/app?x=1#here');
  assert.equal(effectiveAddress(undefined), DEFAULT_ADDRESS);
  assert.equal(effectiveAddress('not a url'), DEFAULT_ADDRESS);
});

test('rejects unsafe and malformed addresses', () => {
  for (const value of ['', 'hello', 'javascript:alert(1)', 'file:///tmp/a', 'chrome://extensions',
    'http://user:pass@example.com/', 'https://user@example.com/', 'http://', null, 42, `https://example.com/${'a'.repeat(4096)}`]) {
    assert.equal(normalizeAddress(value), null, String(value));
  }
});

test('excludes both default and configured services including loopback aliases', () => {
  const orca = 'http://127.0.0.1:6768/app';
  for (const url of ['http://127.0.0.1:6768/chat', 'http://localhost:6768/', 'http://[::1]:6768/',
    'http://127.0.0.2:6768/', 'http://foo.localhost:6768/', 'http://localhost:30141/']) {
    assert.equal(allowedTarget(url, orca), false, url);
  }
  for (const url of ['http://localhost:6769/', 'https://localhost:6768/', 'https://example.com/article']) {
    assert.equal(allowedTarget(url, orca), true, url);
  }
  assert.equal(allowedTarget('https://chat.example.com/private', 'https://chat.example.com/app'), false);
  assert.equal(allowedTarget('https://chromewebstore.google.com/'), false);
  assert.equal(allowedTarget('chrome://settings/'), false);
  assert.equal(allowedTarget('invalid'), false);
  assert.equal(sameService('https://example.com/', 'https://example.com:443/path'), true);
  assert.equal(sameService('http://example.com/', 'http://other.example.com/'), false);
});
