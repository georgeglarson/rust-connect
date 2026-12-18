// Web page call log, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`. The call objects are written here in
// the API's shape, with the event names and keys the S21 sent (the
// recording is tests/fixtures/upstream-wire/telephony/s21_calls.json,
// used by the Rust tests). Issue #200.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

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
  const ctx = vm.createContext({ tr, ...globals });
  vm.runInContext(sayInSource, ctx);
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
  assert.equal(f.tone, 'call-missed');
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
  const timers = [];
  const { routePluginEvent } = load(['routePluginEvent', 'scheduleCallsRefresh'], {
    renderPluginData: (p) => seen.push(`render ${p}`),
    refreshData: (p) => seen.push(`refresh ${p}`),
    awayDevices: new Set(), scheduleSmsRefresh: () => {}, logEvent: () => {},
    callsRefreshTimer: null, clearTimeout() {}, setTimeout: (f) => timers.push(f),
    document: { getElementById: (id) => ({ classList: { contains: (c) => c === 'active' && id === 'pane-telephony' } }) },
  });
  routePluginEvent('TelephonyUpdate', { type: 'TelephonyUpdate', device_id: 'd', info: { event: 'ringing' } });
  timers.forEach(t => t());
  assert.deepEqual(seen, ['refresh telephony']);
});

test('switching phones forgets the other phone\'s calls', () => {
  let cleared = 0;
  const el = () => ({ style: {}, classList: { add() {}, remove() {} }, innerHTML: '', textContent: '', replaceChildren() {}, appendChild() {} });
  const els = { 'telephony-state': { ...el(), replaceChildren() { cleared++; } } };
  const ctx = {
    tr,
    document: { getElementById: id => (els[id] ??= el()), querySelectorAll: () => [], createElement: () => el() },
    paneResets: 0, awayDevices: new Set(), TABS: [], knownDevices: [], applyTabs() {}, loadDevices() {}, refreshDeviceState() {}, resetSmsView() {},
    callsSeq: 3, callsShown: 1, callsRefreshTimer: null, clearTimeout() {}, currentDeviceId: 'phone-a', awayDevices: new Set(), paneResets: 0,
  };
  vm.createContext(ctx);
  vm.runInContext(sayInSource, ctx);
  vm.runInContext(['selectDevice', 'resetDevicePanes', 'resetCallsView'].map(cut).join('\n'), ctx);
  ctx.resetSettings = ctx.withdrawLock = () => {};
  vm.runInContext("selectDevice('phone-b')", ctx);
  assert.equal(cleared, 1);
  assert.equal(vm.runInContext('callsShown', ctx), 3, 'loads in flight before the switch are retired');
});

// Review findings on #200: a burst of call events, or a phone switch,
// must not let an older or other phone's list paint last.
function callsPage({ fetchAPI, device = 'a', open = 'pane-telephony' } = {}) {
  const painted = [];
  const timers = [];
  const ctx = { awayDevices: new Set(), tr,
    currentDeviceId: device, awayDevices: new Set(), paneResets: 0, linkedNote: null, callsSeq: 0, callsShown: 0, callsRefreshTimer: null,
    smsListSeq: 0, smsListShown: 0, openSmsThreadId: null,
    fetchAPI,
    renderPluginData: (p, d) => painted.push(JSON.parse(JSON.stringify(d))),
    scheduleSmsRefresh() {}, logEvent() {}, console: { warn() {} },
    setTimeout: (f) => { timers.push(f); return timers.length; },
    clearTimeout: (id) => { if (id) timers[id - 1] = null; },
    document: { getElementById: (id) => ({ replaceChildren() {}, classList: { contains: (c) => c === 'active' && id === open } }) },
  };
  vm.createContext(ctx);
  const names = ['refreshData', 'routePluginEvent', 'scheduleCallsRefresh', 'resetCallsView'];
  vm.runInContext(names.map(cut).join('\n') + `\n;globalThis.__f = {${names.join(',')}};`, ctx);
  return { f: ctx.__f, ctx, painted, timers, run: () => timers.splice(0).forEach(t => t && t()) };
}

test('a burst of call events reloads the list once', async () => {
  let gets = 0;
  const { f, run } = callsPage({ fetchAPI: async () => { gets++; return { data: { calls: [] } }; } });
  f.routePluginEvent('TelephonyUpdate', {});
  f.routePluginEvent('TelephonyUpdate', {});
  run();
  await new Promise(r => setImmediate(r));
  assert.equal(gets, 1);
});

test('an older call list finishing last does not paint', async () => {
  const replies = [];
  const fetchAPI = () => new Promise(r => replies.push(r));
  const { f, painted } = callsPage({ fetchAPI });
  const first = f.refreshData('telephony');
  const second = f.refreshData('telephony');
  replies[1]({ data: { calls: ['newer'] } }); await second;
  replies[0]({ data: { calls: ['older'] } }); await first;
  assert.deepEqual(painted, [{ calls: ['newer'] }]);
});

test("a call list for the phone you left does not paint", async () => {
  const replies = [];
  const fetchAPI = () => new Promise(r => replies.push(r));
  const { f, ctx, painted } = callsPage({ fetchAPI });
  const load1 = f.refreshData('telephony');
  ctx.currentDeviceId = 'b';
  replies[0]({ data: { calls: ['phone a'] } }); await load1;
  assert.deepEqual(painted, []);
});

test('switching phones drops a pending reload and abandons one in flight', async () => {
  const replies = [];
  let gets = 0;
  const fetchAPI = () => { gets++; return new Promise(r => replies.push(r)); };
  const { f, ctx, painted, run } = callsPage({ fetchAPI });
  const load1 = f.refreshData('telephony');
  f.routePluginEvent('TelephonyUpdate', {});
  f.resetCallsView();          // selectDevice('a') again: same phone id
  run();
  assert.equal(gets, 1, 'the pending reload was dropped');
  replies[0]({ data: { calls: ['before the switch'] } }); await load1;
  assert.deepEqual(painted, []);
});

test('an older call list still paints when the newer load fails', async () => {
  const replies = [];
  const fetchAPI = () => new Promise((ok, fail) => replies.push({ ok, fail }));
  const { f, painted } = callsPage({ fetchAPI });
  const first = f.refreshData('telephony');
  const second = f.refreshData('telephony');
  replies[1].fail(new Error('HTTP 500')); await second;
  replies[0].ok({ data: { calls: ['older'] } }); await first;
  assert.deepEqual(painted, [{ calls: ['older'] }]);
});

test('call events do not reload a hidden call list', async () => {
  let gets = 0;
  const { f, run } = callsPage({ fetchAPI: async () => { gets++; return { data: { calls: [] } }; }, open: 'pane-sms' });
  f.routePluginEvent('TelephonyUpdate', {});
  run();
  await new Promise(r => setImmediate(r));
  assert.equal(gets, 0);
});

test('leaving the Calls tab before the reload fires skips it', async () => {
  let gets = 0;
  const page = callsPage({ fetchAPI: async () => { gets++; return { data: { calls: [] } }; } });
  page.f.routePluginEvent('TelephonyUpdate', {});
  page.ctx.document = { getElementById: (id) => ({ classList: { contains: (c) => c === 'active' && id === 'pane-sms' } }) };
  page.run();
  await new Promise(r => setImmediate(r));
  assert.equal(gets, 0);
});
