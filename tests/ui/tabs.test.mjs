// The tab list of the shipped page, run against a small stand-in for the
// document. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, markup } from './world.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const between = (from, to) => page.slice(page.indexOf(from), page.indexOf(to, page.indexOf(from)));
const code = between('const TABS = [', '// The plugins, as whoever')
  + between('function selectDevice(id)', '// Empties every pane')
  + between('function switchTab(', '// One queue for the daemon');

// What the Galaxy S21 says it can do (its Technical details).
const s21 = {
  incoming_capabilities: [
    'kdeconnect.battery', 'kdeconnect.clipboard', 'kdeconnect.clipboard.connect', 'kdeconnect.connectivity_report',
    'kdeconnect.contacts.request_all_uids_timestamps', 'kdeconnect.contacts.request_vcards_by_uid', 'kdeconnect.findmyphone.request',
    'kdeconnect.mousepad.request', 'kdeconnect.shareinputdevices.request', 'kdeconnect.mousepad.keyboardstate', 'kdeconnect.mpris',
    'kdeconnect.mpris.request', 'kdeconnect.notification.request', 'kdeconnect.notification.reply', 'kdeconnect.notification.action',
    'kdeconnect.ping', 'kdeconnect.notification', 'kdeconnect.runcommand', 'kdeconnect.runcommand.output', 'kdeconnect.sftp.request',
    'kdeconnect.share.request', 'kdeconnect.share.request.update', 'kdeconnect.sms.request', 'kdeconnect.sms.request_conversations',
    'kdeconnect.sms.request_conversation', 'kdeconnect.sms.request_attachment', 'kdeconnect.systemvolume',
    'kdeconnect.telephony.request_mute',
  ],
  outgoing_capabilities: [
    'kdeconnect.battery', 'kdeconnect.clipboard', 'kdeconnect.clipboard.connect', 'kdeconnect.connectivity_report',
    'kdeconnect.contacts.response_uids_timestamps', 'kdeconnect.contacts.response_vcards', 'kdeconnect.digitizer.session',
    'kdeconnect.digitizer', 'kdeconnect.findmyphone.request', 'kdeconnect.shareinputdevices', 'kdeconnect.mousepad.request',
    'kdeconnect.mpris.request', 'kdeconnect.mpris', 'kdeconnect.notification', 'kdeconnect.ping', 'kdeconnect.presenter',
    'kdeconnect.notification.request', 'kdeconnect.mousepad.echo', 'kdeconnect.mousepad.keyboardstate', 'kdeconnect.runcommand.request',
    'kdeconnect.sftp', 'kdeconnect.share.request', 'kdeconnect.sms.messages', 'kdeconnect.sms.attachment_file',
    'kdeconnect.systemvolume.request', 'kdeconnect.telephony',
  ],
};
const ALWAYS = ['core', 'notifications', 'clipboard', 'settings', 'events'];

function element(attrs = {}) {
  const el = {
    attrs: { ...attrs }, hidden: false, children: [],
    getAttribute: (n) => (n in el.attrs ? el.attrs[n] : null),
    setAttribute: (n, v) => { el.attrs[n] = String(v); },
    focus: () => { el.document.activeElement = el; },
  };
  const classes = new Set((attrs.class ?? '').split(/\s+/).filter(Boolean));
  el.classList = {
    add: (c) => classes.add(c), remove: (c) => classes.delete(c),
    contains: (c) => classes.has(c), toggle: (c, on) => (on ? classes.add(c) : classes.delete(c)),
  };
  el.dataset = Object.fromEntries(Object.entries(attrs).filter(([n]) => n.startsWith('data-')).map(([n, v]) => [n.slice(5), v]));
  return el;
}

function open() {
  const document = { activeElement: null, documentElement: { dir: 'ltr' } };
  let buttons = [];
  const strip = element({ id: 'plugin-tabs' });
  Object.defineProperty(strip, 'innerHTML', {
    set(html) {
      buttons = [...html.matchAll(/<button([^>]*)>/g)].map(([, a]) => {
        const b = element(Object.fromEntries([...a.matchAll(/([\w-]+)="([^"]*)"/g)].map((m) => [m[1], m[2]])));
        b.document = document;
        return b;
      });
    },
    get: () => '',
  });
  const panes = [...page.matchAll(/<div id="pane-(\w+)"[^>]*? class="([^"]*)"/g)].map(([, id, cls]) => {
    const p = element({ id: `pane-${id}`, class: cls });
    p.document = document;
    return p;
  });
  const any = new Map();
  Object.assign(document, {
    getElementById: (id) => (id === 'plugin-tabs' ? strip
      : panes.find((p) => p.attrs.id === id) ?? (any.has(id) ? any.get(id) : any.set(id, Object.assign(element(), { style: {} })).get(id))),
    querySelectorAll: (sel) => (sel.includes('.tab-pane') ? panes
      : sel.includes(':not([hidden])') ? buttons.filter((b) => !b.hidden) : buttons),
    querySelector: (sel) => (sel === '.tab-pane.active' ? panes.find((p) => p.classList.contains('active')) : null),
  });
  const ctx = vm.createContext({
    tr, document, knownDevices: [], currentDeviceId: null,
    withdrawLock() {}, resetDevicePanes() {}, resetSmsView() {}, resetSettings() {}, loadDevices() {}, refreshDeviceState() {},
    refreshData() {}, loadRemoteCommands() {}, loadControl() {}, loadTransfers() {}, saveSettings() {}, loadFeatures() {},
    loadNotifyApps() {}, loadCommands() {},
  });
  vm.runInContext(code, ctx);
  const ids = () => [...vm.runInContext('TABS.map((t) => t.id)', ctx)];
  return { ctx, document, ids, buttons: () => buttons, panes, active: () => panes.find((p) => p.classList.contains('active')).attrs.id };
}

test('a phone gets no Volume or Commands tab', () => {
  const { ctx } = open();
  const shown = [...ctx.visibleTabs(s21)];
  assert.deepEqual(shown.filter((id) => ['volume', 'remotecommands'].includes(id)), []);
  for (const id of ['sms', 'telephony', 'files', 'mpris', 'control', 'battery']) assert.ok(shown.includes(id), id);
});

test('a device with empty lists shows every tab', () => {
  const { ctx, ids } = open();
  for (const device of [{}, { incoming_capabilities: [], outgoing_capabilities: [] }, null]) {
    assert.deepEqual([...ctx.visibleTabs(device)], ids());
  }
});

test('always-shown tabs stay', () => {
  const { ctx } = open();
  for (const device of [s21, { outgoing_capabilities: ['kdeconnect.ping'], incoming_capabilities: [] }]) {
    for (const id of ALWAYS) assert.ok(ctx.visibleTabs(device).includes(id), id);
  }
  assert.deepEqual([...ctx.visibleTabs({ outgoing_capabilities: ['kdeconnect.ping'] })], ['core', 'notifications', 'clipboard', 'settings', 'events']);
});

test('the tab list is marked up as one', () => {
  const o = open();
  o.ctx.selectDevice('a');
  assert.match(page, /id="plugin-tabs"[^>]*role="tablist"/);
  const bs = o.buttons();
  assert.equal(bs.length, o.ids().length);
  bs.forEach((b, i) => {
    const id = o.ids()[i];
    assert.equal(b.attrs.role, 'tab');
    assert.equal(b.attrs['aria-controls'], `pane-${id}`);
    assert.equal(b.attrs['aria-selected'], i === 0 ? 'true' : 'false');
    assert.equal(b.attrs.tabindex, i === 0 ? '0' : '-1');
  });
  o.ctx.switchTab('sms', bs[2]);
  assert.deepEqual(bs.map((b) => b.attrs['aria-selected']).filter((v) => v === 'true').length, 1);
  assert.equal(bs[2].attrs['aria-selected'], 'true');
  assert.deepEqual(bs.map((b) => b.attrs.tabindex), bs.map((_, i) => (i === 2 ? '0' : '-1')));
  const panes = [...page.matchAll(/<div id="pane-\w+"[^>]*>/g)].map((m) => m[0]);
  assert.equal(panes.length, o.ids().length);
  for (const p of panes) assert.match(p, /role="tabpanel"/);
});

test('arrow keys move between tabs', () => {
  const o = open();
  o.ctx.selectDevice('a');
  const bs = o.buttons();
  const press = (key, from) => {
    let prevented = false;
    o.ctx.moveTab({ key, target: from, preventDefault() { prevented = true; } });
    return prevented;
  };
  const last = bs.at(-1);
  o.ctx.switchTab('events', last);
  assert.ok(press('ArrowRight', last));
  assert.equal(o.document.activeElement, bs[0], 'wraps to the first');
  assert.equal(o.active(), 'pane-core', 'and opens it');
  press('ArrowLeft', bs[0]);
  assert.equal(o.document.activeElement, last, 'wraps back');
  press('Home', last);
  assert.equal(o.document.activeElement, bs[0]);
  press('End', bs[0]);
  assert.equal(o.document.activeElement, last);
  assert.deepEqual(bs.filter((b) => b.attrs.tabindex === '0'), [last]);
  assert.equal(press('a', last), false, 'other keys are left alone');
  o.document.documentElement.dir = 'rtl';
  press('ArrowLeft', bs[0]);
  assert.equal(o.document.activeElement, bs[1], 'right to left swaps the arrows');
});

test('arrow keys skip a tab the device cannot use', () => {
  const o = open();
  o.ctx.selectDevice('a');
  o.ctx.applyTabs(s21);
  const shown = o.buttons().filter((b) => !b.hidden);
  assert.equal(shown.length, o.ctx.visibleTabs(s21).length);
  const beforeVolume = o.buttons().find((b) => b.dataset.tab === 'mpris');
  o.ctx.moveTab({ key: 'ArrowRight', target: beforeVolume, preventDefault() {} });
  assert.equal(o.document.activeElement.dataset.tab, 'control');
});

test('a tab that disappears while open sends the page to the device tab', () => {
  const o = open();
  o.ctx.selectDevice('a');
  o.ctx.switchTab('volume', o.buttons().find((b) => b.dataset.tab === 'volume'));
  assert.equal(o.active(), 'pane-volume');
  o.ctx.applyTabs(s21);
  assert.equal(o.active(), 'pane-core');
  assert.ok(o.buttons().find((b) => b.dataset.tab === 'volume').hidden);
  assert.equal(o.buttons()[0].attrs.tabindex, '0');
});

test('a link to a tab the device lacks opens the device tab', () => {
  const o = open();
  o.ctx.selectDevice('a');
  o.ctx.applyTabs(s21);
  const volume = o.buttons().find((b) => b.dataset.tab === 'volume');
  o.ctx.switchTab('volume', volume);
  assert.equal(o.active(), 'pane-core');
});

test('the list of tabs is named by the selected device', () => {
  assert.match(markup, /<div class="tabs" id="plugin-tabs" role="tablist" aria-labelledby="selected-device-name">/);
});

test('arrows with a modifier are left to the browser', () => {
  const w = world();
  const tabs = [w.node({ dataset: { tab: 'a' } }), w.node({ dataset: { tab: 'b' } })];
  w.doc.querySelectorAll = () => tabs;
  w.ctx.switchTab = () => { throw new Error('switched'); };
  w.doc.documentElement = { dir: 'ltr' };
  w.run('moveTab');
  for (const mod of ['altKey', 'ctrlKey', 'metaKey']) {
    w.ctx.moveTab({ key: 'ArrowRight', target: tabs[0], [mod]: true, preventDefault() { throw new Error('prevented'); } });
  }
});

// ---- the review panel's fix wave

test('a tab that goes while it has the focus gives the focus to the device tab', () => {
  const o = open();
  o.ctx.selectDevice('a');
  const volume = o.buttons().find((b) => b.dataset.tab === 'volume');
  // As a browser does: a focused element that is hidden gives the focus to the page.
  o.document.body = {};
  for (const b of o.buttons()) {
    let hidden = b.hidden;
    Object.defineProperty(b, 'hidden', {
      get: () => hidden,
      set: (v) => { hidden = v; if (v && o.document.activeElement === b) o.document.activeElement = o.document.body; },
    });
  }
  volume.focus();
  assert.equal(o.document.activeElement, volume);
  o.ctx.applyTabs(s21);
  assert.equal(o.document.activeElement, o.buttons()[0]);
});

test('a tab that goes while the focus is elsewhere leaves the focus alone', () => {
  const o = open();
  o.ctx.selectDevice('a');
  const other = element();
  other.document = o.document;
  other.focus();
  o.ctx.applyTabs(s21);
  assert.equal(o.document.activeElement, other);
});

test('a known device gets its tabs at once, with no flash of all of them', () => {
  const o = open();
  o.ctx.knownDevices = [{ id: 'a', ...s21 }];
  o.ctx.selectDevice('a');
  assert.ok(o.buttons().find((b) => b.dataset.tab === 'volume').hidden);
  assert.ok(!o.buttons().find((b) => b.dataset.tab === 'sms').hidden);
});

test('a device not known yet shows every tab until it is', () => {
  const o = open();
  o.ctx.selectDevice('a');
  assert.ok(o.buttons().every((b) => !b.hidden));
});

test('a device that only sends share requests has a Files tab', () => {
  const o = open();
  const device = { outgoing_capabilities: ['kdeconnect.share.request'], incoming_capabilities: ['kdeconnect.ping'] };
  assert.ok(o.ctx.visibleTabs(device).includes('files'));
  const none = { outgoing_capabilities: ['kdeconnect.ping'], incoming_capabilities: [] };
  assert.ok(!o.ctx.visibleTabs(none).includes('files'));
});

// ---- round 2 after #185: links for a device with no Messages tab

function linkedWorld(hash) {
  const o = open();
  const ids = page.slice(page.indexOf('function openLinked('), page.indexOf('async function tryRingSound()'));
  const write = page.slice(page.indexOf('function writeSms('), page.indexOf('\n        }\n', page.indexOf('function writeSms(')) + 11);
  // The tab buttons by their ids, as the page has them.
  const byId = o.document.getElementById;
  o.document.getElementById = (id) => o.buttons().find((b) => b.attrs.id === id) ?? byId(id);
  // A detail that says the device sends no messages.
  const detail = { ...s21, outgoing_capabilities: s21.outgoing_capabilities.filter((c) => !c.startsWith('kdeconnect.sms')) };
  const asked = [];
  Object.assign(o.ctx, {
    location: { hash, pathname: '/ui/' },
    history: { replaceState: () => {} },
    fetchAPI: async (...a) => { asked.push(a); return { data: { notifications: [], threads: [] } }; },
    loadAllSmsThreads: async () => ({ threads: [] }),
    viewSmsThread: async () => {},
    smsThreadNames: {}, smsRecipients: null,
    newSms() { o.ctx.smsRecipients = []; }, renderSmsRecipients() {}, countSms() {},
    refreshDeviceState: async () => { await new Promise(setImmediate); o.ctx.applyTabs(detail); },
  });
  vm.runInContext(`${sayInSource}\nlet linkedNote = null;\n${ids}\n${write}`, o.ctx);
  return { ...o, asked };
}
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise(setImmediate); };

test('a conversation link for a device that sends no messages opens the notification', async () => {
  const o = linkedWorld('#conversation=a/7');
  o.ctx.openLinked([{ id: 'a' }]);
  await settle();
  assert.equal(o.active(), 'pane-notifications');
  assert.equal(vm.runInContext('linkedNote', o.ctx), 'a/7');
  assert.deepEqual(o.asked, [], 'no conversation was looked for');
});

test('a write link for a device that sends no messages fills nothing in and says why', async () => {
  const o = linkedWorld('#write=a/%2B1555/hi');
  o.ctx.openLinked([{ id: 'a' }]);
  await settle();
  assert.equal(o.active(), 'pane-core');
  assert.equal(o.ctx.smsRecipients, null);
  assert.equal(o.document.getElementById('core-status').textContent, 'This device cannot show messages here.');
});
