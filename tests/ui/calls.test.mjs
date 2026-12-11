// Web page call log, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`. Packets are the scrubbed S21 calls in
// tests/fixtures/upstream-wire/telephony/s21_calls.json, as the API
// returns them (issue #200).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

function cut(name) {
  const start = page.search(new RegExp(`(async )?function ${name}\\(`));
  assert.ok(start >= 0, `${name} not in page`);
  let depth = 0;
  for (let i = page.indexOf('{', start); i < page.length; i++) {
    if (page[i] === '{') depth++;
    if (page[i] === '}' && --depth === 0) return page.slice(start, i + 1);
  }
  throw new Error(`unbalanced ${name}`);
}

function load(names, globals) {
  const ctx = vm.createContext({ ...globals });
  vm.runInContext(names.map(cut).join('\n') + `\n;globalThis.__f = {${names.join(',')}};`, ctx);
  return ctx.__f;
}

const fns = () => load(['callFields', 'smsTime', 'formatTime'], {});
const at = 1797018000000; // 2026-12-11, ms

test('a call shows the number the phone sent', () => {
  const f = fns().callFields({ event: 'ringing', phoneNumber: '+15550000001', receivedAt: at });
  assert.equal(f.number, '+15550000001');
});

test('a call shows when it arrived', () => {
  const f = fns().callFields({ event: 'ringing', phoneNumber: '+15550000001', receivedAt: at });
  assert.equal(f.time, new Date(at).toLocaleString());
});

test('a missed call gets the missed icon and a plain label', () => {
  const f = fns().callFields({ event: 'missedCall', phoneNumber: '+15550000001', receivedAt: at });
  assert.equal(f.icon, '📵');
  assert.equal(f.color, '#ff4444');
  assert.equal(f.label, 'missed call');
});

test('an answered call that ended shows how long it lasted', () => {
  const f = fns().callFields({ event: 'talking', phoneNumber: '+15550000001', receivedAt: at, endedAt: at + 7000 });
  assert.equal(f.label, 'answered, 7 s');
});

test('ringing that ended says rang; open ringing says ringing', () => {
  const { callFields } = fns();
  assert.equal(callFields({ event: 'ringing', receivedAt: at, endedAt: at + 9000 }).label, 'rang');
  assert.equal(callFields({ event: 'ringing', receivedAt: at }).label, 'ringing');
});

test('a call with no number says Unknown', () => {
  assert.equal(fns().callFields({ event: 'ringing', receivedAt: at }).number, 'Unknown');
});

test('a live call event reloads the list instead of painting the event', () => {
  const seen = [];
  const { routePluginEvent } = load(['routePluginEvent'], {
    renderPluginData: (p) => seen.push(`render ${p}`),
    refreshData: (p) => seen.push(`refresh ${p}`),
    scheduleSmsRefresh: () => {}, logEvent: () => {},
  });
  routePluginEvent('TelephonyUpdate', { type: 'TelephonyUpdate', device_id: 'd', info: { event: 'ringing' } });
  assert.deepEqual(seen, ['refresh telephony']);
});
