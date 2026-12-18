// A failed action says why in the status line of the pane where it was
// started. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr } from './tr.mjs';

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
  vm.runInContext(functions(...names), ctx);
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
  assert.equal(says(p, 'sms-status'), 'it said no');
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

test('a failed cancel of a transfer shows in the files pane', async () => {
  const src = page.slice(page.indexOf('cancel.onclick = () => cancelTransfer'));
  const line = src.slice(0, src.indexOf('\n'));
  assert.match(line, /transfers-status/);
});

test('the notification buttons show a failure in the notifications pane', () => {
  const src = page.slice(page.indexOf('const button = (text, run, name'));
  assert.match(src.slice(0, 700), /notifications-status/);
});
