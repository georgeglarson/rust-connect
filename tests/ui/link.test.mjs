// What the page does when the selected phone leaves, comes back or is
// swapped for another, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { deviceTables } from './world.mjs';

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

function open(tab, { fetchAPI = async () => ({ data: {} }) } = {}) {
  const els = {};
  const el = (id) => (els[id] ??= { textContent: 'old', cleared: 0, style: {}, replaceChildren() { this.cleared++; } });
  const seen = { asked: [], painted: [], resets: [], timers: [] };
  const ctx = vm.createContext({
    tr,
    paneResets: 0, linkedNote: null, notesSeq: 0, notesShown: 0, sftpSeq: 0, sftpShown: 0, awayDevices: new Set(), lastNotifications: {}, currentDeviceId: 'a', console: { warn() {} },
    fetchAPI: (m, p) => { seen.asked.push(p); return fetchAPI(m, p); },
    renderPluginData: (p, d) => { seen.painted.push(p); seen.data = d; },
    renderDevices() {}, logEvent() {}, knownDevices: [{ id: 'a', state: 'connected' }],
    loadRemoteCommands: () => seen.asked.push(`commands, ${ctx.knownDevices[0].state}`),
    resetCallsView: () => seen.resets.push('calls'),
    scheduleSmsRefresh: () => seen.asked.push('sms, shortly'), scheduleCallsRefresh() {},
    setTimeout: (f, ms) => seen.timers.push([f, ms]),
    document: { getElementById: el, querySelector: () => ({ id: `pane-${tab}` }) },
  });
  const names = ['routePluginEvent', 'phoneLinkChanged', 'resetDevicePanes', 'refreshData'];
  vm.runInContext(sayInSource, ctx);
  vm.runInContext(names.map(cut).join('\n') + `\n;globalThis.__f = {${names.join(',')}};`, ctx);
  const linked = (id, connected) => ctx.__f.phoneLinkChanged(id, connected);
  return { f: ctx.__f, ctx, els, el, seen, linked };
}

// The page's event stream, with the daemon's frames fed in by hand.
function stream(o) {
  const listeners = {};
  Object.assign(o.ctx, {
    eventSource: null, API_BASE: '', apiKey: '', loadDevices() {},
    askRinging: async () => { o.seen.askedRinging = true; },
    EventSource: function () { this.addEventListener = (n, f) => { listeners[n] = f; }; },
  });
  vm.runInContext(cut('setupSSE') + '\n;setupSSE();', o.ctx);
  return {
    snapshot: (...devices) => listeners.snapshot({ data: JSON.stringify({ devices }) }),
    event: (e) => o.ctx.eventSource.onmessage({ data: JSON.stringify(e) }),
  };
}

test('a phone that leaves takes its data off the page, and nothing is read back', () => {
  const { linked, els, seen } = open('battery');
  linked('a', false);
  assert.equal(els['battery-level'].textContent, '--%');
  assert.equal(els['battery-charging'].textContent, 'Unknown');
  assert.equal(els['sftp-info'].textContent, '');
  assert.equal(els['clipboard-result'].textContent, '');
  assert.equal(els['mpris-players'].cleared, 1);
  assert.deepEqual(seen.resets, ['calls']);
  assert.deepEqual(seen.asked, []);
});

test('the commands of a device stay while it is away', () => {
  const { linked, seen } = open('remotecommands');
  linked('a', false);
  linked('a', true);
  assert.deepEqual(seen.asked, ['commands, disconnected', 'commands, connected']);
});

test('a device without a battery shows no level', () => {
  const o = open('battery');
  o.ctx.console.log = () => {};
  const parts = ['batteryLeft', 'signalLines', 'renderPluginData'].map(cut).join('\n');
  vm.runInContext(parts + '\n;globalThis.__r = renderPluginData;', o.ctx);
  o.ctx.__r('battery', { current_charge: 60, is_charging: false, seconds_left: 8100 });
  assert.equal(o.els['battery-left'].textContent, 'About 2 h 15 min left');
  o.ctx.__r('battery', { current_charge: 60, is_charging: true, seconds_left: 1800 });
  assert.equal(o.els['battery-left'].textContent, 'Full in about 30 min');
  o.ctx.__r('battery', { current_charge: 0, is_charging: false });
  assert.equal(o.els['battery-left'].textContent, '');
  assert.equal(o.els['battery-level'].textContent, '0%');
  o.ctx.__r('battery', { current_charge: -1, is_charging: false });
  assert.equal(o.els['battery-level'].textContent, '--%');
  assert.equal(o.els['battery-charging'].textContent, 'Unknown');
});

test('every SIM has a line of its own, written as text', () => {
  const o = open('battery');
  const rows = [];
  o.el('signal').replaceChildren = (...shown) => rows.push(shown.map((row) => row.textContent));
  o.ctx.document.createElement = () => ({});
  o.ctx.console.log = () => {};
  const parts = ['batteryLeft', 'signalLines', 'renderPluginData'].map(cut).join('\n');
  vm.runInContext(parts + '\n;globalThis.renderPluginData = renderPluginData;', o.ctx);
  const sims = [{ name: '<b>Work', network_type: '5G', signal_strength: 4 }, { network_type: 'LTE', signal_strength: 0 }];
  for (const some of [sims, sims.slice(1), []]) o.f.routePluginEvent('ConnectivityUpdate', { device_id: 'a', sims: some });
  assert.deepEqual(rows, [
    ['<b>Work: 5G, signal 4 of 4', 'SIM 2: LTE, signal 0 of 4'],
    ['LTE, signal 0 of 4'],
    ['No SIM'],
  ]);
});

test('a phone that comes back fills the open tab', () => {
  for (const [tab, path, more = []] of [['battery', 'battery', ['/devices/a/connectivity']], ['mpris', 'mpris'], ['files', 'sftp']]) {
    const { linked, seen } = open(tab);
    linked('a', true);
    assert.deepEqual(seen.asked, [`/devices/a/${path}`, ...more]);
    assert.deepEqual(seen.resets, ['calls'], 'the page may have missed it leaving');
  }
  const { linked, seen } = open('core');
  linked('a', true);
  assert.deepEqual(seen.asked, []);
});

// As the daemon sends it: DeviceEvent::StateChanged.
test('state changes are followed for every phone', () => {
  const change = (device_id, old_state, new_state) => ({ event_type: 'state_changed', device_id, old_state, new_state });
  const o = open('battery');
  const s = stream(o);
  s.event(change('a', 'discovered', 'paired'));
  assert.deepEqual([o.seen.resets, o.seen.asked], [[], []], 'not a disconnect');
  s.event(change('b', 'connected', 'disconnected'));
  assert.deepEqual([...o.ctx.awayDevices], ['b']);
  assert.deepEqual([o.seen.resets, o.seen.asked], [[], []], 'not the selected phone');
  s.event(change('b', 'disconnected', 'connected'));
  s.event(change('a', 'connected', 'disconnected'));
  assert.deepEqual([...o.ctx.awayDevices], ['a']);
  assert.equal(o.seen.resets.length, 1);
});

test('what was sent before the phone left does not come back', () => {
  const { linked, f, seen } = open('battery');
  const battery = { type: 'Battery', device_id: 'a', current_charge: 80 };
  linked('a', false);
  f.routePluginEvent('Battery', battery);
  assert.deepEqual(seen.painted, []);
  linked('a', true);
  f.routePluginEvent('Battery', battery);
  assert.deepEqual(seen.painted, ['battery']);
});

test('the notification list drops a phone that leaves, also from a late answer', () => {
  const o = open('notifications');
  const made = () => {
    const e = { style: {}, kids: [], text: '', replaceChildren(...c) { this.kids = c; }, append(...c) { this.kids.push(...c); } };
    Object.defineProperty(e, 'textContent', { get: () => e.text + e.kids.map(k => k.textContent ?? '').join(''), set: (t) => { e.text = t; } });
    return e;
  };
  const list = made();
  Object.assign(o.ctx, {
    console: { log() {}, warn() {} }, formatTime: (t) => `at ${t}`,
    document: {
      getElementById: (id) => id === 'notifications-list' ? list : o.el(id), createElement: made,
      querySelector: () => ({ id: 'pane-notifications' }),
    },
  });
  Object.assign(o.ctx, { replyDrafts: new Map(), icons: new Map(), knownDevices: [] });
  vm.runInContext(['renderPluginData', 'renderNotifications', 'noteKey', 'notificationRow'].map(cut).join('\n'), o.ctx);
  // The names GET /notifications gives these fields.
  const note = (deviceId, more) => ({ deviceId, id: deviceId, appName: 'App', title: `from ${deviceId}`, isCancel: false, receivedAt: '2026-12-12T07:09:56Z', ...more });
  const both = { notifications: [note('a'), note('b'), note('a', { id: 'x', title: 'dismissed', isCancel: true })] };
  o.ctx.renderPluginData('notifications', both);
  assert.match(list.textContent, /at 2026-12-12T07:09:56Z.*from a.*from b/);
  assert.doesNotMatch(list.textContent, /dismissed/);
  o.linked('b', false); // not the selected phone
  assert.match(list.textContent, /from a/);
  assert.doesNotMatch(list.textContent, /from b/);
  o.ctx.renderPluginData('notifications', both);
  assert.doesNotMatch(list.textContent, /from b/);
  assert.deepEqual(o.seen.asked, []);
  o.linked('b', true);
  assert.deepEqual(o.seen.asked, ['/notifications?limit=200']);
});

test('a load still running when the phone leaves or returns is not painted', async () => {
  for (const connected of [false, true]) {
    for (const [plugin, painted] of [['battery', []], ['notifications', ['notifications']]]) {
      const answers = [];
      const { f, linked, seen } = open('core', { fetchAPI: () => new Promise(r => answers.push(r)) });
      const load = f.refreshData(plugin);
      linked('a', connected);
      answers[0]({ data: {} });
      await load;
      assert.deepEqual(seen.painted, painted, `${plugin} ${connected}`);
    }
  }
});

test('a tab opened while the daemon still forgets the phone shows nothing old', async () => {
  const { f, linked, seen } = open('core');
  linked('a', false);
  for (const tab of ['battery', 'sms', 'mpris', 'telephony']) await f.refreshData(tab);
  assert.deepEqual(seen.asked, []);
  await f.refreshData('notifications');
  await f.refreshData('sftp');
  assert.deepEqual(seen.asked, ['/notifications?limit=200', '/devices/a/sftp'], "every phone's, and a mount left over");
});

test('a mount that is gone leaves the page', async () => {
  const { f, els } = open('files', { fetchAPI: async () => { throw new Error('not found'); } });
  await f.refreshData('battery');
  assert.equal(els['sftp-info'], undefined);
  await f.refreshData('sftp');
  assert.equal(els['sftp-info'].textContent, '');
});

test('of two overlapping file server loads the newer one stays', async () => {
  const settle = { paints: (w) => w.ok({ data: {} }), clears: (w) => w.fail(new Error('not found')) };
  for (const older of ['paints', 'clears']) {
    for (const newer of ['paints', 'clears']) {
      const waiting = [];
      const { f, el, seen } = open('files', { fetchAPI: () => new Promise((ok, fail) => waiting.push({ ok, fail })) });
      const loads = [f.refreshData('sftp'), f.refreshData('sftp')];
      settle[newer](waiting[1]);
      await loads[1];
      const pane = [seen.painted.length, el('sftp-info').textContent];
      assert.deepEqual(pane, newer === 'paints' ? [1, 'old'] : [0, '']);
      settle[older](waiting[0]);
      await loads[0];
      assert.deepEqual([seen.painted.length, el('sftp-info').textContent], pane, `${older} after ${newer}`);
    }
  }
});

test('a late list of notifications does not replace a newer one', async () => {
  const answers = [];
  const { f, seen } = open('notifications', { fetchAPI: () => new Promise((r) => answers.push(r)) });
  const loads = [f.refreshData('notifications'), f.refreshData('notifications')];
  answers[1]({ data: 'new' });
  await loads[1];
  answers[0]({ data: 'old' });
  await loads[0];
  assert.deepEqual(seen.painted, ['notifications']);
  assert.equal(seen.data, 'new');
});

test('new contacts give the conversations their names', () => {
  const { f, seen } = open('sms');
  f.routePluginEvent('ContactsUpdate', { type: 'ContactsUpdate', device_id: 'a' });
  assert.deepEqual(seen.asked, ['sms, shortly']);
});

test('a page that was cut off catches up from the snapshot', () => {
  const at = (state, id = 'a') => {
    const o = open('battery');
    stream(o).snapshot({ id, state });
    return o;
  };
  assert.equal(at('disconnected').els['battery-level'].textContent, '--%');
  assert.deepEqual(at('connected').seen.asked, ['/devices/a/battery', '/devices/a/connectivity']);
  const other = at('disconnected', 'b');
  assert.deepEqual([other.seen.resets, other.seen.asked], [[], []], 'nothing selected on that phone');
});

test('the badges follow the device as the API describes it, its type first', () => {
  const badges = (d) => {
    const { ctx, el } = open('core');
    ctx.renderPairing = ctx.offerLock = ctx.offerMonitor = ctx.applyTabs = () => {};
    ctx.document.createElement = () => ({});
    const shown = el('selected-device-badges');
    shown.replaceChildren = (...children) => { shown.children = children; };
    vm.runInContext(deviceTables + cut('shownAs') + cut('renderDeviceDetails'), ctx);
    ctx.d = d;
    ctx.late = { ...d, id: 'b', name: 'another' };
    vm.runInContext('renderDeviceDetails(d); renderDeviceDetails(late)', ctx);
    assert.equal(el('selected-device-name').textContent, 'a', 'an answer about another one is late');
    return shown.children.map((b) => `${b.className}: ${b.textContent}`);
  };
  assert.deepEqual(badges({ id: 'a', device_type: 'phone', state: 'connected', pair_state: 'paired' }),
    ['badge type: Phone', 'badge paired: Paired', 'badge connected: Connected']);
  assert.deepEqual(badges({ id: 'a', device_type: 'laptop', state: 'disconnected', pair_state: 'paired' }),
    ['badge type: Laptop', 'badge paired: Paired']);
  assert.deepEqual(badges({ id: 'a', device_type: 'unknown', state: 'connected', pair_state: 'not_paired' }),
    ['badge type: Unknown', 'badge connected: Connected']);
  // The type is the peer's word: it stays text.
  assert.deepEqual(badges({ id: 'a', device_type: '<img src=x>', state: 'connected', pair_state: 'requested_by_peer' }),
    ['badge type: <img src=x>', 'badge connected: Connected', 'badge pairreq: Pair request']);
});

test('no button asks for what Android never answers', () => {
  const asked = [...page.matchAll(/requestData\('(\w+)'\)/g)].map(m => m[1]);
  assert.deepEqual(asked, ['sms', 'mpris']);
  assert.match(page, /action\('findmyphone'\)/);
});

test('the notifications of every phone are kept current', () => {
  const o = open('notifications');
  stream(o).event({ type: 'Notification', device_id: 'b' });
  assert.deepEqual(o.seen.asked, ['/notifications?limit=200']);
});

test('the files tab reads no setting, and another device can be asked', () => {
  const o = open('files');
  const read = [];
  Object.assign(o.ctx, { refreshData() {}, loadTransfers() {}, saveSettings: (change) => read.push(change) });
  o.ctx.document.querySelectorAll = () => [];
  o.ctx.document.getElementById = (id) => Object.assign(o.el(id), { classList: { add() {} } });
  vm.runInContext(cut('switchTab'), o.ctx);
  o.ctx.switchTab('files', { classList: { add() {} }, setAttribute() {} });
  assert.deepEqual(read, []);
  o.el('browse-files').disabled = true;
  o.f.resetDevicePanes();
  assert.equal(o.el('browse-files').disabled, false);
});

test('the snapshot names the devices, and what it leaves out is asked', () => {
  const o = open('notifications');
  stream(o).snapshot({ id: 'b', state: 'connected', name: 'New' });
  assert.equal(o.ctx.knownDevices[0].name, 'New');
  assert.ok(o.seen.askedRinging, 'nor does the page know whether it rings');
});

test('a notification that is gone is no longer looked for', async () => {
  let answer;
  const o = open('notifications', { fetchAPI: () => new Promise((done) => { answer = done; }) });
  o.ctx.linkedNote = 'a/gone';
  let read = o.f.refreshData('notifications');
  o.ctx.linkedNote = 'a/new';
  answer({ data: {} });
  await read;
  assert.equal(o.ctx.linkedNote, 'a/new', 'asked for before it was');
  read = o.f.refreshData('notifications');
  answer({ data: {} });
  await read;
  assert.equal(o.ctx.linkedNote, null);
});
