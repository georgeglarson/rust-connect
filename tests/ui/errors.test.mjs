// A failed action says why in the status line of the pane where it was
// started. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, red, commandWorld, markup } from './world.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const functions = (...names) => names.map((name) => {
  const start = page.search(new RegExp(`(async )?function ${name}\\(`));
  assert.ok(start >= 0, name);
  return page.slice(start, page.indexOf('\n        }\n', start) + 11);
}).join('\n');

function open(names, extra = {}) {
  const els = {};
  const el = (id) => (els[id] ??= { textContent: '', value: '', style: {}, dataset: {}, disabled: false });
  const ctx = vm.createContext({
    tr, currentDeviceId: 'd', logEvent() {}, loadDevices() {}, setTimeout, prompt: () => null,
    pressed: new Map(), awayDevices: new Set(), lastNotifications: { notifications: [] },
    fetchAPI: async () => { throw new Error('it said no'); },
    document: { getElementById: el },
    ...extra,
  });
  vm.runInContext(`${sayInSource}\n${functions(...names)}`, ctx);
  return { ctx, el };
}

const says = (p, id) => p.el(id).textContent;

test('a failed ping, ring, connect or unpair shows in the status line of This device', async () => {
  const p = open(['action']);
  for (const what of ['ping', 'findmyphone', 'disconnect', 'unpair']) {
    p.el('core-status').textContent = '';
    await p.ctx.action(what);
    assert.equal(says(p, 'core-status'), 'it said no', what);
  }
});

test('a failed ask for data shows in the status line of its own pane', async () => {
  const p = open(['requestData']);
  await p.ctx.requestData('mpris');
  assert.equal(says(p, 'mpris-status'), 'it said no');
  await p.ctx.requestData('sms');
  assert.equal(says(p, 'sms-list-status'), 'it said no');
});

test('a failed Stop of the ringing shows next to the button', async () => {
  const p = open(['found'], { ringingSeq: 0, ringingShown: 'd', showRinging() {} });
  await p.ctx.found();
  assert.equal(says(p, 'ringing-status'), 'it said no');
});

test('a failed clipboard set shows in the clipboard pane', async () => {
  const p = open(['setClipboard']);
  await p.ctx.setClipboard();
  assert.equal(says(p, 'clipboard-result'), 'it said no');
});

test('a failed notification shows under its button, and a good one clears it', async () => {
  const p = open(['sendNotification']);
  await p.ctx.sendNotification();
  assert.equal(says(p, 'send-notification-status'), 'it said no');
  p.ctx.fetchAPI = async () => ({});
  await p.ctx.sendNotification();
  assert.equal(says(p, 'send-notification-status'), '');
});

test('a failed dismiss of all shows in the notifications pane', async () => {
  const p = open(['dismissAllNotifications'], {
    lastNotifications: { notifications: [{ id: 'n', deviceId: 'd', isClearable: true }] },
  });
  await p.ctx.dismissAllNotifications();
  assert.equal(says(p, 'notifications-status'), 'it said no');
});

test('a failed media control shows in the media pane', async () => {
  const p = open(['askPlayer']);
  await p.ctx.askPlayer('vlc', { action: 'Pause' });
  assert.equal(says(p, 'mpris-status'), 'it said no');
});

test('a failed volume change shows in the volume pane', async () => {
  const p = open(['askOutput']);
  await p.ctx.askOutput('hdmi', { muted: true });
  assert.equal(says(p, 'volume-status'), 'it said no');
});

test('a failure is not told in the pane of another device', async () => {
  const gone = (p) => async () => { p.ctx.currentDeviceId = 'e'; throw new Error('it said no'); };
  const cases = [
    [['action'], (c) => c.action('ping'), 'core-status'],
    [['lockDevice'], (c) => c.lockDevice(true), 'core-status'],
    [['useAsMonitor'], (c) => c.useAsMonitor(true), 'core-status'],
    [['cancelPairing'], (c) => c.cancelPairing(), 'core-status'],
    [['requestData'], (c) => c.requestData('sms'), 'sms-list-status'],
    [['sendNotification'], (c) => c.sendNotification(), 'send-notification-status'],
    [['askPlayer'], (c) => c.askPlayer('vlc', {}), 'mpris-status'],
    [['askOutput'], (c) => c.askOutput('hdmi', {}), 'volume-status'],
    [['askForCommand'], (c) => c.askForCommand('d', 'edit'), 'remote-commands-status'],
  ];
  for (const [names, run, id] of cases) {
    const p = open(names);
    p.ctx.fetchAPI = gone(p);
    await run(p.ctx);
    assert.equal(says(p, id), '', names[0]);
  }
});

test('a failure looks like one, and a line that is cleared does not', async () => {
  const classes = new Set();
  const p = open(['setClipboard']);
  p.el('clipboard-result').classList = { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) };
  await p.ctx.setClipboard();
  assert.ok(classes.has('error'));
  p.ctx.sayIn('clipboard-result', 'Sent');
  assert.ok(!classes.has('error'));
});

test('a missing status line does not stop the action from reporting', async () => {
  const p = open(['requestData'], { document: { getElementById: () => null } });
  await p.ctx.requestData('battery');
});

test('every line that can say a failure is a status line the stylesheet colours', () => {
  const markup = page.slice(0, page.indexOf('<script'));
  const script = page.slice(page.indexOf('<script'));
  assert.match(markup, /\[role="status"\]\.error\s*\{/);
  const ids = new Set([...script.matchAll(/sayIn\('([\w-]+)'/g)].map((m) => m[1]));
  for (const m of script.matchAll(/requestData\('(\w+)'\)/g)) ids.add(`${m[1]}-status`);
  for (const m of markup.matchAll(/requestData\('(\w+)'\)/g)) ids.add(`${m[1]}-status`);
  ids.add('sms-status');
  ids.add('sms-list-status');
  ids.add('sftp-status');
  ids.add('control-status');
  ids.add('search-status');
  ids.add('computer-status');
  ids.add('report-status');
  ids.add('share-text-status');
  assert.ok(ids.size >= 10);
  for (const id of ids) {
    const tag = new RegExp(`<[a-z]+ [^>]*id="${id}"[^>]*>`).exec(markup)?.[0];
    assert.ok(tag, `${id} is not in the page`);
    assert.match(tag, /role="status"/, id);
  }
});

test('a failure and then a success on the clipboard line leaves no failure mark', async () => {
  const classes = new Set();
  const p = open(['reportClipboard']);
  p.el('clipboard-result').classList = { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) };
  await p.ctx.reportClipboard(async () => { throw new Error('it said no'); });
  assert.equal(says(p, 'clipboard-result'), 'it said no');
  assert.ok(classes.has('error'));
  await p.ctx.reportClipboard(async () => 'Sent to this device.');
  assert.equal(says(p, 'clipboard-result'), 'Sent to this device.');
  assert.ok(!classes.has('error'));
});

test('a failure and then a success on the messages line leaves no failure mark', () => {
  const classes = new Set();
  const p = open(['setSmsStatus']);
  p.el('sms-status').classList = { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) };
  p.ctx.setSmsStatus('no', true);
  assert.ok(classes.has('error'));
  p.ctx.setSmsStatus('Sending…');
  assert.ok(!classes.has('error'));
});

test('sayOn marks a failure and the next word clears it', () => {
  const w = world();
  w.run('sayOn');
  const el = w.node();
  w.ctx.sayOn(el, 'no', true);
  assert.ok(red(el));
  w.ctx.sayOn(el, 'Saved');
  assert.ok(!red(el));
  assert.equal(el.textContent, 'Saved');
});

test('a setting that was refused is red, and Saved clears it', async () => {
  const w = commandWorld();
  const field = w.button();
  w.ctx.fetchAPI = async (method) => { if (method === 'PUT') throw new Error('not allowed'); return { data: {} }; };
  await w.ctx.saveSettings({ battery_low: true }, field);
  assert.ok(red(w.status));
  w.ctx.fetchAPI = async () => ({ data: {} });
  await w.ctx.saveSettings({ battery_low: true }, field);
  assert.equal(w.status.textContent, 'Saved');
  assert.ok(!red(w.status));
});

test('the failures of the search, the sound, the folder, the report and the files are red', async () => {
  const w = world();
  w.run('searchAgain', 'tryRingSound', 'chooseFolder', 'reportLog', 'browseFiles', 'unmountFiles');
  const status = w.node();
  w.ctx.statusFor = () => status;
  w.ctx.refreshData = () => {};
  await w.ctx.searchAgain();
  assert.ok(red(w.els['search-status']), 'search');
  await w.ctx.tryRingSound();
  assert.ok(red(status), 'sound');
  status.classList.toggle('error', false);
  w.ctx.document.querySelector = () => w.node();
  await w.ctx.chooseFolder();
  assert.ok(red(status), 'folder');
  await w.ctx.browseFiles();
  assert.ok(red(w.els['sftp-status']), 'browse');
  w.els['sftp-status'].classList.toggle('error', false);
  await w.ctx.unmountFiles();
  assert.ok(red(w.els['sftp-status']), 'unmount');
});

test('every failure writer says failed, and the Files line is a status line', () => {
  const script = page.slice(page.indexOf('<script'));
  assert.doesNotMatch(script, /textContent = tr\(e\.message\)/);
  assert.doesNotMatch(script, /textContent = tr\('Not sent/);
  assert.doesNotMatch(script, /textContent = tr\('That did not arrive/);
  assert.match(markup, /<p id="sftp-status"[^>]*role="status"/);
});

test('resetting the settings clears the failure mark of the card lines', () => {
  const w = world();
  const card = w.node();
  card.classList.toggle('error', true);
  w.doc.querySelectorAll = (s) => (s === '.card-status' ? [card] : []);
  Object.assign(w.ctx, { lockSettings() {}, showFeatures() {}, showSettings() {} });
  vm.runInContext('let scrollToCommands = false;', w.ctx);
  w.run('resetSettings');
  w.ctx.resetSettings();
  assert.ok(!red(card));
});

test('no file manager is said in red', async () => {
  const w = world();
  w.ctx.fetchAPI = async () => ({ data: { opened: false } });
  w.ctx.refreshData = () => {};
  w.run('browseFiles');
  await w.ctx.browseFiles();
  assert.equal(w.els['sftp-status'].textContent, 'No file manager could be started on this computer.');
  assert.ok(red(w.els['sftp-status']));
});

// ---- the review panel's fix wave

test('a failed read of the encryption details is red, and a good one is not', async () => {
  const w = world();
  w.els.encryption = w.node({ open: true });
  w.ctx.encryptionText = () => 'fine';
  vm.runInContext('let encryptionSeq = 0;', w.ctx);
  w.run('showEncryption');
  await w.ctx.showEncryption();
  assert.equal(w.els['encryption-status'].textContent, 'it said no');
  assert.ok(red(w.els['encryption-status']));
  w.ctx.fetchAPI = async () => ({ data: {} });
  await w.ctx.showEncryption();
  assert.equal(w.els['encryption-text'].textContent, 'fine');
  assert.ok(!red(w.els['encryption-status']));
});

test('no failure is written to a line through a variable', () => {
  const script = page.slice(page.indexOf('<script'));
  assert.doesNotMatch(script, /textContent = tr\('Could not load this conversation/);
});

test('a failed Stop for the ringing is cleared when the banner changes', async () => {
  const w = world();
  w.ctx.knownDevices = [];
  vm.runInContext('let ringingSeq = 0, ringingShown = null;', w.ctx);
  w.run('showRinging', 'found');
  await w.ctx.found();
  assert.equal(w.els['ringing-status'].textContent, 'it said no');
  assert.ok(red(w.els['ringing-status']));
  w.ctx.showRinging('d');
  assert.equal(w.els['ringing-status'].textContent, '');
  assert.ok(!red(w.els['ringing-status']));
  await w.ctx.found();
  assert.ok(red(w.els['ringing-status']));
  w.ctx.showRinging(null);
  assert.equal(w.els['ringing-status'].textContent, '');
});

function sendWorld(device = 'd') {
  const w = world({ crypto, URLSearchParams, API_BASE: '', apiKey: '', fetch: async () => ({ ok: true }) });
  w.ctx.currentDeviceId = device;
  w.els['share-open'] = w.node({ checked: false });
  const events = [];
  w.ctx.logEvent = (type, msg) => events.push([type, msg]);
  w.ctx.loadTransfers = async () => [];
  w.ctx.cancelTransfer = async () => {};
  vm.runInContext('const latestBatch = new Map();', w.ctx);
  w.run('sendFiles', 'sendingFailed', 'dropFiles', 'dragFiles');
  return { ...w, events };
}

test('a good send clears the failure the last batch left', async () => {
  const w = sendWorld();
  w.ctx.sayIn('transfers-status', 'a.txt was not sent: no', true);
  await w.ctx.sendFiles([{ name: 'b.txt', size: 1, lastModified: 1 }]);
  assert.equal(w.els['transfers-status'].textContent, '');
  assert.ok(!red(w.els['transfers-status']));
});

test('a drop of text clears the failure of a folder that was dropped before', () => {
  const w = sendWorld();
  w.ctx.sayIn('transfers-status', 'A folder cannot be sent.', true);
  w.els['share-drop'] = w.node();
  w.els['share-text'] = w.node();
  w.ctx.dropFiles({
    preventDefault() {},
    dataTransfer: { items: [], files: [], getData: (type) => (type === 'text/plain' ? 'hello' : '') },
  });
  assert.equal(w.els['transfers-status'].textContent, '');
});

test('a send that failed for a device no longer selected still reaches the Log', async () => {
  const w = sendWorld('other');
  await w.ctx.sendingFailed('d', 'batch', 'a.txt', 'it said no');
  assert.equal(w.els['transfers-status']?.textContent ?? '', '', 'not on this device line');
  assert.equal(w.events.length, 1);
  assert.equal(w.events[0][0], 'API_ERROR');
  assert.match(w.events[0][1], /a\.txt/);
  assert.match(w.events[0][1], /it said no/);
});

// ---- the re-review follow-ups

test('the banner clears a failed Stop only when the ringing device changes', async () => {
  const w = world();
  w.ctx.knownDevices = [];
  vm.runInContext('let ringingSeq = 0, ringingShown = null;', w.ctx);
  w.run('showRinging', 'found');
  w.ctx.showRinging('d');
  await w.ctx.found();
  assert.ok(red(w.els['ringing-status']));
  w.ctx.showRinging('d');
  assert.equal(w.els['ringing-status'].textContent, 'it said no', 'same device: kept');
  w.ctx.showRinging('e');
  assert.equal(w.els['ringing-status'].textContent, '', 'new device: cleared');
});

test('the encryption failure has a status line of its own, and the text is not a live region', async () => {
  assert.match(markup, /<p class="card-status" role="status" id="encryption-status"><\/p>/);
  assert.doesNotMatch(markup, /<pre id="encryption-text"[^>]*(?:role|aria-live)=/);
  const w = world();
  w.els.encryption = w.node({ open: true });
  w.ctx.encryptionText = () => 'fine';
  vm.runInContext('let encryptionSeq = 0;', w.ctx);
  w.run('showEncryption');
  await w.ctx.showEncryption();
  assert.equal(w.els['encryption-status'].textContent, 'it said no');
  assert.ok(red(w.els['encryption-status']));
  assert.equal(w.els['encryption-text']?.textContent ?? '', '');
  w.ctx.fetchAPI = async () => ({ data: {} });
  await w.ctx.showEncryption();
  assert.equal(w.els['encryption-text'].textContent, 'fine');
  assert.equal(w.els['encryption-status'].textContent, '');
  assert.ok(!red(w.els['encryption-status']));
});

// ---- one save at a time: the separate small fixes

test('a slow encryption failure after a later success is not shown', async () => {
  const w = world();
  w.els.encryption = w.node({ open: true });
  w.ctx.encryptionText = () => 'fine';
  vm.runInContext('let encryptionSeq = 0;', w.ctx);
  w.run('showEncryption');
  let fail;
  w.ctx.fetchAPI = () => new Promise((_, no) => { fail = no; });
  const slow = w.ctx.showEncryption();
  w.ctx.fetchAPI = async () => ({ data: {} });
  await w.ctx.showEncryption();
  fail(new Error('it said no'));
  await slow;
  assert.equal(w.els['encryption-text'].textContent, 'fine');
  assert.equal(w.els['encryption-status'].textContent, '');
  assert.ok(!red(w.els['encryption-status']));
});

// ---- panel round 3

test('another device selected: every failure line of the device panes is empty and not red', async () => {
  const w = world();
  w.ctx.resetCallsView = () => {};
  vm.runInContext('let paneResets = 0;', w.ctx);
  w.run('action', 'resetDevicePanes');
  await w.ctx.action('ping');
  assert.ok(red(w.els['core-status']), 'Ping failed on A');
  const lines = ['core-status', 'send-notification-status', 'mpris-status', 'volume-status', 'remote-commands-status', 'transfers-status'];
  for (const id of lines.slice(1)) w.ctx.sayIn(id, 'it said no', true);
  w.ctx.resetDevicePanes();
  for (const id of lines) {
    assert.equal(w.els[id].textContent, '', id);
    assert.ok(!red(w.els[id]), id);
  }
});

test('a failed Stop answered after another device began ringing says nothing there', async () => {
  const w = world();
  vm.runInContext('let ringingSeq = 0, ringingShown = null, knownDevices = [];', w.ctx);
  w.run('showRinging', 'found');
  w.ctx.showRinging('a');
  let fail;
  w.ctx.fetchAPI = () => new Promise((_, no) => { fail = no; });
  const stopping = w.ctx.found();
  w.ctx.showRinging('b');
  fail(new Error('it said no'));
  await stopping;
  assert.equal(w.els['ringing-status'].textContent, '');
  assert.ok(!red(w.els['ringing-status']));
  // For the same ringing it is said.
  w.ctx.fetchAPI = async () => { throw new Error('it said no'); };
  await w.ctx.found();
  assert.equal(w.els['ringing-status'].textContent, 'it said no');
});

test('a failed Stop is not said on a later ringing of the same device', async () => {
  const w = world();
  vm.runInContext('let ringingSeq = 0, ringingShown = null, knownDevices = [];', w.ctx);
  w.run('showRinging', 'found');
  w.ctx.showRinging('a');
  let fail;
  w.ctx.fetchAPI = () => new Promise((_, no) => { fail = no; });
  const stopping = w.ctx.found();
  // B rings, then A again, before Stop for the first ringing is answered.
  w.ctx.showRinging('b');
  w.ctx.showRinging('a');
  fail(new Error('it said no'));
  await stopping;
  assert.equal(w.els['ringing-status'].textContent, '');
  assert.ok(!red(w.els['ringing-status']));
});

test('a failure from an older batch goes to the Log, not to the line of the newer one', async () => {
  const w = sendWorld();
  const uploads = [];
  w.ctx.fetch = () => new Promise((ok, no) => uploads.push({ ok, no }));
  const older = w.ctx.sendFiles([{ name: 'a.txt', size: 1, lastModified: 1 }]);
  while (uploads.length < 1) await tick();
  const newer = w.ctx.sendFiles([{ name: 'b.txt', size: 1, lastModified: 1 }]);
  while (uploads.length < 2) await tick();
  uploads[0].no(new Error('it said no'));
  await older;
  assert.equal(w.els['transfers-status'].textContent, '', 'the newer batch line stays clear');
  assert.match(w.events.at(-1)?.[1] ?? '', /a\.txt was not sent/);
  // A failure of the newer, latest batch is said.
  uploads[1].no(new Error('no room'));
  await newer;
  assert.equal(w.els['transfers-status'].textContent, 'b.txt was not sent: no room');
});

test('a failure of the latest batch to a device is said there after a send to another device', async () => {
  const w = sendWorld('a');
  const uploads = [];
  w.ctx.fetch = () => new Promise((ok, no) => uploads.push({ ok, no }));
  const toA = w.ctx.sendFiles([{ name: 'a.txt', size: 1, lastModified: 1 }]);
  while (uploads.length < 1) await tick();
  w.ctx.currentDeviceId = 'b';
  const toB = w.ctx.sendFiles([{ name: 'b.txt', size: 1, lastModified: 1 }]);
  while (uploads.length < 2) await tick();
  w.ctx.currentDeviceId = 'a';
  uploads[0].no(new Error('it said no'));
  await toA;
  assert.equal(w.els['transfers-status'].textContent, 'a.txt was not sent: it said no');
  assert.ok(red(w.els['transfers-status']));
  uploads[1].ok({ ok: true });
  await toB;
});

// ---- round 2 after #185

test('a failed Stop is said after a fresh snapshot of the same ringing, not after a new start of it', async () => {
  const w = world();
  vm.runInContext('let ringingSeq = 0, ringingShown = null, knownDevices = [];', w.ctx);
  w.run('showRinging', 'found');
  w.ctx.showRinging('a', true);
  let fail;
  w.ctx.fetchAPI = () => new Promise((_, no) => { fail = no; });
  let stopping = w.ctx.found();
  // The page read the computer again: the same ringing.
  w.ctx.showRinging('a');
  fail(new Error('it said no'));
  await stopping;
  assert.equal(w.els['ringing-status'].textContent, 'it said no');
  assert.ok(red(w.els['ringing-status']));
  // The same device began ringing again: that is another ringing.
  w.ctx.sayIn('ringing-status', '');
  stopping = w.ctx.found();
  w.ctx.showRinging('a', true);
  fail(new Error('it said no'));
  await stopping;
  assert.equal(w.els['ringing-status'].textContent, '');
  // The event says when a ringing starts.
  assert.match(page, /showRinging\(payload\.ringing \? payload\.device_id : null, payload\.ringing\)/);
});

// ---- Chinese review: a log entry under pre-wrap

test('a log entry shows its time, badge and text with no blank lines or indentation', () => {
  const w = world();
  w.run('logEvent');
  const log = w.doc.getElementById('event-log');
  log.prepend = (entry) => log.children.unshift(entry);
  w.ctx.logEvent('API_ERROR', '<b>it</b> said no');
  w.ctx.logEvent('SSE', 'later');
  const text = (el) => (typeof el === 'string' ? el : el.children.length ? el.children.map(text).join('') : el.textContent);
  const [newest, oldest] = log.children;
  assert.equal(newest.className, 'log-entry');
  assert.match(text(newest), /^\[[^\]\n]+\] SSE later$/);
  assert.match(text(oldest), /^\[[^\]\n]+\] API_ERROR <b>it<\/b> said no$/, 'the text is text, not markup');
  const badge = oldest.children.find((c) => typeof c === 'object' && /badge/.test(c.className));
  assert.equal(badge.className, 'badge log-error');
  assert.equal(newest.children.find((c) => typeof c === 'object' && /badge/.test(c.className)).className, 'badge log-sse');
});
