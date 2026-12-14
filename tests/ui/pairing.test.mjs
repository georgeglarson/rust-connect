// What the page shows while a pairing waits, after it failed and once it is
// done, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

// The whole section, its table of reasons included.
const start = page.indexOf('// --- Pairing ---');
const section = page.slice(start, page.indexOf('// --- Generic Actions ---', start));

function open(fetchAPI = async () => ({})) {
  const els = {};
  const el = (id) => (els[id] ??= { textContent: '', style: {}, dataset: {}, open: false });
  const seen = { asked: [], alerts: [], loads: 0 };
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'a',
    fetchAPI: (method, path) => { seen.asked.push(`${method} ${path}`); return fetchAPI(); },
    alert: (text) => seen.alerts.push(text),
    loadDevices: () => { seen.loads++; },
    document: { getElementById: el },
  });
  vm.runInContext(section, ctx);
  const shown = (id) => el(id).style.display !== 'none';
  return { ctx, el, seen, shown, render: (d) => ctx.renderPairing({ id: 'a', ...d }) };
}

test("a device's request shows its key, to accept or reject", () => {
  const p = open();
  p.render({ pair_state: 'requested_by_peer', verification_key: '00F8F3CE' });
  assert.equal(p.el('sas-key').textContent, '00F8F3CE');
  assert.ok(p.shown('sas-display') && p.shown('pair-button') && p.shown('pair-cancel'));
  assert.equal(p.el('pair-button').textContent, 'Accept');
  assert.equal(p.el('pair-cancel').textContent, 'Reject');
});

test('a request from here shows its key, to cancel', () => {
  const p = open();
  p.render({ pair_state: 'requested', verification_key: '00F8F3CE', pairing_failure: 'timed_out' });
  assert.ok(p.shown('sas-display') && p.shown('pair-cancel') && !p.shown('pair-button'));
  assert.equal(p.el('pair-cancel').textContent, 'Cancel');
  assert.ok(!p.shown('pairing-failure'));
});

test('a failed pairing says why, until it is tried again', () => {
  const p = open();
  p.render({ pair_state: 'not_paired', pairing_failure: 'clocks_differ', verification_key: 'old' });
  assert.match(p.el('pairing-failure').textContent, /clock/);
  assert.ok(p.shown('pairing-failure') && p.shown('pair-button'));
  assert.ok(!p.shown('sas-display') && !p.shown('pair-cancel') && !p.shown('encryption'));
  for (const now of [{ pair_state: 'not_paired' }, { pair_state: 'paired', pairing_failure: 'timed_out' }]) {
    p.render(now);
    assert.ok(!p.shown('pairing-failure'));
  }
});

test('cancelling asks the daemon and reads the devices again', async () => {
  const p = open(async () => { throw new Error('nothing to cancel'); });
  await p.ctx.cancelPairing();
  assert.deepEqual(p.seen.asked, ['DELETE /devices/a/pair']);
  assert.deepEqual(p.seen.alerts, ['nothing to cancel']);
  assert.equal(p.seen.loads, 1);
});

test('the encryption of a paired device is read when opened, and is that device\'s', async () => {
  const info = { own_fingerprint: '0a0b', device_fingerprint: 'ff01', protocol_version: 8 };
  const p = open(async () => ({ data: info }));
  p.render({ pair_state: 'paired' });
  assert.ok(p.shown('encryption'));
  await p.ctx.showEncryption();
  assert.deepEqual(p.seen.asked, []);

  p.el('encryption').open = true;
  await p.ctx.showEncryption();
  const text = p.el('encryption-text').textContent;
  assert.match(text, /not kept/);
  assert.match(text, /0a:0b/);
  assert.match(text, /ff:01/);

  // Paired again there is another key.
  p.render({ pair_state: 'not_paired' });
  p.render({ pair_state: 'paired' });
  assert.equal(p.el('encryption').open, false);
  assert.equal(p.el('encryption-text').textContent, '');

  p.el('encryption').open = true;
  const late = p.ctx.showEncryption();
  p.ctx.currentDeviceId = 'b';
  p.render({ id: 'b', pair_state: 'paired' });
  await late;
  assert.equal(p.el('encryption-text').textContent, '');
  assert.equal(p.el('encryption').open, false);
});
