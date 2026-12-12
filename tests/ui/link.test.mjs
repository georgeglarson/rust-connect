// What the page does when the selected phone leaves, comes back or is
// swapped for another, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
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

function open(tab, { fetchAPI = async () => ({ data: {} }) } = {}) {
  const els = {};
  const el = (id) => (els[id] ??= { textContent: 'old', cleared: 0, style: {}, replaceChildren() { this.cleared++; } });
  const seen = { asked: [], painted: [], resets: [], timers: [] };
  const ctx = vm.createContext({
    paneResets: 0, currentDeviceId: 'a', console: { warn() {} },
    fetchAPI: (m, p) => { seen.asked.push(p); return fetchAPI(m, p); },
    renderPluginData: (p) => seen.painted.push(p),
    renderDevices() {}, logEvent() {},
    resetSmsView: () => seen.resets.push('sms'),
    resetCallsView: () => seen.resets.push('calls'),
    scheduleSmsRefresh: () => seen.asked.push('sms, shortly'), scheduleCallsRefresh() {},
    setTimeout: (f, ms) => seen.timers.push([f, ms]),
    document: { getElementById: el, querySelector: () => ({ id: `pane-${tab}` }) },
  });
  const names = ['routePluginEvent', 'phoneLinkChanged', 'resetDevicePanes', 'refreshData'];
  vm.runInContext(names.map(cut).join('\n') + `\n;globalThis.__f = {${names.join(',')}};`, ctx);
  return { f: ctx.__f, ctx, els, el, seen };
}

// As the daemon sends it: DeviceEvent::StateChanged.
const went = { event_type: 'state_changed', device_id: 'a', old_state: 'connected', new_state: 'disconnected' };
const came = { event_type: 'state_changed', device_id: 'a', old_state: 'disconnected', new_state: 'connected' };

test('a phone that leaves takes its data off the page, and nothing is read back', () => {
  const { f, els, seen } = open('battery');
  f.routePluginEvent('state_changed', went);
  assert.equal(els['battery-level'].textContent, '--%');
  assert.equal(els['battery-charging'].textContent, 'Unknown');
  assert.equal(els['sftp-info'].textContent, '');
  assert.equal(els['mpris-players'].cleared, 1);
  assert.deepEqual(seen.resets, ['sms', 'calls']);
  assert.deepEqual(seen.asked, []);
});

test('a phone that comes back fills the open tab', () => {
  for (const [tab, path] of [['battery', 'battery'], ['mpris', 'mpris'], ['files', 'sftp']]) {
    const { f, seen } = open(tab);
    f.routePluginEvent('state_changed', came);
    assert.deepEqual(seen.asked, [`/devices/a/${path}`]);
    assert.deepEqual(seen.resets, []);
  }
  const { f, seen } = open('core');
  f.routePluginEvent('state_changed', came);
  assert.deepEqual(seen.asked, []);
});

test('a change that is not a disconnect leaves the tabs alone', () => {
  const { f, seen } = open('battery');
  f.routePluginEvent('state_changed', { ...went, old_state: 'discovered', new_state: 'paired' });
  assert.deepEqual([seen.resets, seen.asked], [[], []]);
});

test('the notification list, which is every phone\'s, is read again a moment later', () => {
  const { f, seen } = open('notifications');
  f.routePluginEvent('state_changed', went);
  assert.deepEqual(seen.asked, []);
  assert.equal(seen.timers[0][1], 1000);
  seen.timers[0][0]();
  assert.deepEqual(seen.asked, ['/notifications']);
});

test('a load still running when the phone leaves is not painted', async () => {
  for (const [plugin, painted] of [['battery', []], ['notifications', ['notifications']]]) {
    let answer;
    const { f, seen } = open('battery', { fetchAPI: () => new Promise(r => { answer = r; }) });
    const load = f.refreshData(plugin);
    f.routePluginEvent('state_changed', went);
    answer({ data: {} });
    await load;
    assert.deepEqual(seen.painted, painted, plugin);
  }
});

test('new contacts give the conversations their names', () => {
  const { f, seen } = open('sms');
  f.routePluginEvent('ContactsUpdate', { type: 'ContactsUpdate', device_id: 'a' });
  assert.deepEqual(seen.asked, ['sms, shortly']);
});

test('a page that was cut off catches up from the snapshot', () => {
  const at = (state, id = 'a') => {
    const o = open('battery');
    const listeners = {};
    Object.assign(o.ctx, {
      eventSource: null, API_BASE: '', apiKey: '',
      EventSource: function () { this.addEventListener = (n, f) => { listeners[n] = f; }; },
    });
    vm.runInContext(cut('setupSSE') + '\n;setupSSE();', o.ctx);
    listeners.snapshot({ data: JSON.stringify({ devices: [{ id, state }] }) });
    return o;
  };
  assert.equal(at('disconnected').els['battery-level'].textContent, '--%');
  assert.deepEqual(at('connected').seen.asked, ['/devices/a/battery']);
  const other = at('disconnected', 'b');
  assert.deepEqual([other.seen.resets, other.seen.asked], [[], []], 'nothing selected on that phone');
});

test('the badges follow the device as the API describes it', () => {
  const badges = (d) => {
    const { ctx, el } = open('core');
    vm.runInContext(cut('renderDeviceDetails'), ctx);
    ctx.d = d;
    vm.runInContext('renderDeviceDetails(d)', ctx);
    return [...el('selected-device-badges').innerHTML.matchAll(/>([^<]+)</g)].map(m => m[1]);
  };
  assert.deepEqual(badges({ id: 'a', state: 'connected', pair_state: 'paired' }), ['Paired', 'Connected']);
  assert.deepEqual(badges({ id: 'a', state: 'disconnected', pair_state: 'paired' }), ['Paired']);
  assert.deepEqual(badges({ id: 'a', state: 'connected', pair_state: 'not_paired' }), ['Connected']);
});

test('no button asks for what Android never answers', () => {
  const asked = [...page.matchAll(/requestData\('(\w+)'\)/g)].map(m => m[1]);
  assert.deepEqual(asked, ['sms', 'mpris']);
  assert.match(page, /action\('findmyphone'\)/);
});
