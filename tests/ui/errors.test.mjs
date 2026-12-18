// A failed action says why in the status line of the pane where it was
// started. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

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
  const p = open(['found'], { ringingSeq: 0, showRinging() {} });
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
    [['requestData'], (c) => c.requestData('sms'), 'sms-status'],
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
