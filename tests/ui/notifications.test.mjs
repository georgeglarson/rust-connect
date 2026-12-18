// The web page's list of phone notifications, and the links that lead to
// one, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const between = (from, to) => page.slice(page.indexOf(from), page.indexOf(to));

function element(kind) {
  return {
    kind, style: {}, kids: [], text: '',
    append(...c) { this.kids.push(...c); },
    replaceChildren(...c) { this.kids = c; },
    set textContent(t) { this.text = t; },
    get textContent() { return this.text + this.kids.map((k) => k.textContent).join('|'); },
    all(kind) { return this.kids.flatMap((k) => [...(k.kind === kind ? [k] : []), ...k.all(kind)]); },
    focus() { this.document.activeElement = this; },
    setSelectionRange(a, b) { this.selected = [a, b]; },
    scrollIntoView() { this.document.scrolled = this; },
  };
}

function open({ hash = '', threads = [], answer = () => ({}), fetch } = {}) {
  const els = {};
  const seen = { sent: [], tabs: [], selected: [], threads: [], revoked: [] };
  const document = {
    activeElement: null,
    createElement: (kind) => Object.assign(element(kind), { document }),
    getElementById: (id) => (els[id] ??= Object.assign(element('div'), { document })),
    querySelectorAll: () => ['core', 'notifications', 'sms', 'settings'],
    querySelector: () => ({ id: `pane-${seen.tabs.at(-1)}` }),
  };
  const ctx = vm.createContext({
    tr,
    document, fetch, apiKey: 'key', URL: { createObjectURL: (blob) => `blob:${blob}`, revokeObjectURL: (url) => seen.revoked.push(url) },
    location: { hash, pathname: '/ui/' },
    history: { replaceState: () => { ctx.location.hash = ''; } },
    TABS: [{ id: 'core' }, { id: 'notifications' }, { id: 'sms' }, { id: 'settings' }],
    awayDevices: new Set(), lastNotifications: {}, knownDevices: [{ id: 'a', name: 'S21' }],
    currentDeviceId: null, smsThreadNames: {},
    formatTime: (t) => t, logEvent() {},
    selectDevice: async (id) => { seen.selected.push(id); ctx.currentDeviceId = id; },
    switchTab: (tab, button) => { assert.equal(tab, button); seen.tabs.push(tab); },
    loadAllSmsThreads: async () => ({ threads }),
    viewSmsThread: async (id) => { seen.threads.push(id); },
    fetchAPI: async (method, path, body) => { seen.sent.push([method, path, body]); return answer(path); },
  });
  vm.runInContext(sayInSource + between('// What is typed in a notification\'s reply', '// What one call row shows.')
    + between('function openLinked(devices)', 'async function tryRingSound()'), ctx);
  const list = document.getElementById('notifications-list');
  return { ctx, els, seen, document, list, show: (...notifications) => ctx.renderNotifications({ notifications }) };
}

const note = (more) => ({
  deviceId: 'a', id: '0|app/x', appName: 'Signal', title: 'Ann', text: 'hi', isCancel: false,
  isClearable: true, receivedAt: 'now', replyId: 'r', actions: ['Mark as read', ''], ...more,
});
const PATH = '/devices/a/notification/0%7Capp%2Fx';

test('a notification is answered, its buttons pressed, and it is dismissed', async () => {
  const { seen, list, show } = open();
  show(note());
  assert.match(list.textContent, /Signal.* on S21.*Ann.*hi/);
  const [send, read, dismiss] = list.all('button');
  assert.deepEqual([send, read, dismiss].map((b) => b.text), ['Send', 'Mark as read', 'Dismiss']);
  const [reply] = list.all('input');
  assert.equal(reply.placeholder, 'Reply to Ann');
  await send.onclick();
  assert.deepEqual(seen.sent, [], 'nothing to send');
  reply.value = 'see you';
  reply.oninput();
  await send.onclick();
  await read.onclick();
  await dismiss.onclick();
  assert.deepEqual(JSON.parse(JSON.stringify(seen.sent)), [
    ['POST', `${PATH}/reply`, { message: 'see you' }],
    ['POST', `${PATH}/action`, { action: 'Mark as read' }],
    ['POST', `${PATH}/dismiss`, null],
  ]);
  assert.equal(list.all('input')[0].value, '', 'sent');
});

test('what cannot be answered or dismissed has no button for it', () => {
  const { els, list, show } = open();
  show(note({ replyId: null, actions: null, isClearable: false }));
  assert.equal(list.all('button').length + list.all('input').length, 0);
  assert.equal(els['dismiss-all'].disabled, true);
});

test('a reply being written outlasts news, and one that failed stays', async () => {
  const { list, show, document } = open({ answer: () => { throw new Error('away'); } });
  show(note());
  let [reply] = list.all('input');
  reply.value = 'see y';
  reply.oninput();
  reply.selectionStart = 3;
  reply.selectionEnd = 4;
  reply.focus();
  show(note({ id: 'other' }), note({ text: 'more' }));
  reply = list.all('input')[1];
  assert.equal(reply.value, 'see y');
  assert.equal(document.activeElement, reply);
  assert.deepEqual(reply.selected, [3, 4]);
  const send = list.all('button')[3];
  await send.onclick();
  assert.equal(send.disabled, false);
  assert.equal(list.all('input')[1].value, 'see y');
  show();
  show(note());
  assert.equal(list.all('input')[0].value, '', 'that one is gone');
});

test('a reply on its way is not sent again, whatever arrives', async () => {
  let answered;
  const { seen, list, show } = open({ answer: () => new Promise((done) => { answered = done; }) });
  show(note());
  list.all('input')[0].value = 'see you';
  list.all('input')[0].oninput();
  const sent = list.all('button')[0].onclick();
  show(note({ text: 'more' }));
  const [send, read] = list.all('button');
  assert.ok(send.disabled && !read.disabled);
  list.all('input')[0].onkeydown({ key: 'Enter' });
  assert.equal(seen.sent.length, 1);
  list.all('input')[0].value = 'and more';
  list.all('input')[0].oninput();
  answered({});
  await sent;
  assert.equal(list.all('button')[0].disabled, false);
  assert.equal(list.all('input')[0].value, 'and more');
});

test('a chat is shown message by message, as text', () => {
  const { list, show } = open();
  show(note({ groupName: 'Friends', conversation: [{ sender: 'Ann', content: '<b>1' }, { sender: 'Bob', content: '2' }, null] }));
  assert.match(list.textContent, /Friends\|Ann: <b>1\|Bob: 2/);
  assert.doesNotMatch(list.textContent, /hi/);
});

test('an icon is read once, with the key', async () => {
  const asked = [];
  const fetch = async (url, { headers }) => { asked.push([url, headers['X-API-Key']]); return { ok: true, blob: async () => 'png' }; };
  const { list, seen, show } = open({ fetch });
  show(note({ iconUrl: '/icon' }));
  show(note({ iconUrl: '/icon' }));
  await new Promise(setImmediate);
  assert.equal(list.all('img')[0].src, 'blob:png');
  assert.deepEqual(asked, [['/icon', 'key']]);
  assert.deepEqual(seen.revoked, []);
  show(note({ iconUrl: '/other' }));
  await new Promise(setImmediate);
  assert.deepEqual(seen.revoked, ['blob:png'], 'nothing shows it any more');
  show();
  await new Promise(setImmediate);
  assert.equal(seen.revoked.length, 2);
});

test('all that can be are dismissed, also when one fails', async () => {
  const { ctx, seen, show } = open({ answer: (path) => { if (path.includes('/one/')) throw new Error('no'); } });
  ctx.awayDevices.add('gone');
  show(note({ id: 'one' }), note({ id: 'stays', isClearable: false }), note({ id: 'two' }), note({ deviceId: 'gone' }));
  await ctx.dismissAllNotifications();
  assert.deepEqual(seen.sent.map(([, path]) => path), ['one', 'two'].map((id) => `/devices/a/notification/${id}/dismiss`));
});

test('a link leads to the notification, once', () => {
  const { ctx, seen, list, show, document } = open({ hash: '#notification=a/0%7Capp%2Fx' });
  ctx.openLinked([{ id: 'b' }]);
  assert.deepEqual(seen.tabs, []);
  ctx.openLinked([{ id: 'a' }]);
  ctx.openLinked([{ id: 'a' }]);
  assert.deepEqual([seen.selected, seen.tabs], [['a'], ['notifications']]);
  show(note({ id: 'other' }), note());
  assert.equal(document.activeElement, list.all('input')[1]);
  assert.equal(document.scrolled, list.kids[1]);
  document.activeElement = null;
  show(note({ id: 'other' }), note());
  assert.equal(document.activeElement, null);
});

test('an SMS link leads to its conversation', async () => {
  const threads = [
    { thread_id: 1, name: null, addresses: [{ address: '+14125550100' }, { address: '+14125550101' }] },
    { thread_id: 2, name: null, addresses: [{ address: '+14125550100' }] },
    { thread_id: 3, name: 'Ann', addresses: [{ address: '+14125550102' }] },
    { thread_id: 4, name: 'Bob', addresses: [{ address: '+14125550103' }] },
    { thread_id: 5, name: 'Bob', addresses: [{ address: '+17245550102' }] },
    { thread_id: 6, name: '5550102', addresses: [{ address: '22000' }] },
    { thread_id: 7, name: '22000', addresses: [{ address: '+14125550107' }] },
    { thread_id: 8, name: null, addresses: [{ address: '+17245550100' }] },
    { thread_id: 9, name: null, addresses: [{ address: '7245550109' }] },
    { thread_id: 10, name: null, addresses: [{ address: '0110' }] },
  ];
  const linked = async (title) => {
    const o = open({
      hash: '#conversation=a/0%7Capp%2Fx', threads,
      answer: () => ({ data: { notifications: [note({ id: 'other', title: 'Ann' }), note({ title })] } }),
    });
    o.ctx.openLinked([{ id: 'a' }]);
    await new Promise(setImmediate);
    return [o.seen.tabs, o.seen.threads];
  };
  assert.deepEqual(await linked('Ann'), [['sms'], [3]]);
  assert.deepEqual(await linked('(412) 555-0100'), [['sms'], [2]]);
  assert.deepEqual(await linked('+1 (724) 555-0109'), [['sms'], [9]]);
  const unsure = [['sms', 'notifications'], []];
  assert.deepEqual(await linked('Bob'), unsure, 'there are two');
  assert.deepEqual(await linked('555-0100'), unsure, 'in two areas');
  assert.deepEqual(await linked('22000'), [['sms'], [6]], 'the number itself first');
  assert.deepEqual(await linked('Room 5550100'), [['sms', 'notifications'], []], 'a name with a number in it');
  assert.deepEqual(await linked('724-555-0110'), unsure, 'a short number is another');
  assert.deepEqual(await linked('Bank'), [['sms', 'notifications'], []]);
});

test('a phone\'s own "Dismiss" button is not the page\'s', async () => {
  const answers = [];
  const { list, show } = open({ answer: () => new Promise((done) => answers.push(done)) });
  const both = note({ actions: ['Dismiss', 'Dismiss'] });
  show(both);
  let [send, phones, ours] = list.all('button');
  assert.deepEqual([send, phones, ours].map((b) => b.text), ['Send', 'Dismiss', 'Dismiss'], 'the same one is there once');
  const first = phones.onclick();
  show(both);
  [send, phones, ours] = list.all('button');
  assert.deepEqual([phones.disabled, !!ours.disabled], [true, false]);
  const second = ours.onclick();
  answers.forEach((done) => done({}));
  await Promise.all([first, second]);
  assert.deepEqual([phones.disabled, ours.disabled], [false, false]);
});

test('an icon that failed late leaves the one read since', async () => {
  const reads = [];
  const { ctx, show } = open({ fetch: () => new Promise((done, failed) => reads.push({ done, failed })) });
  const withIcon = note({ iconUrl: '/icon' });
  show(withIcon);
  show();
  show(withIcon);
  reads[0].failed(new Error('gone'));
  await new Promise((done) => setTimeout(done));
  show(withIcon);
  assert.equal(reads.length, 2, 'it is not read again');
});

test('a failed Dismiss shows in the notifications line, and a later press clears it', async () => {
  let works = false;
  const p = open({ answer: () => { if (!works) throw new Error('phone is away'); return {}; } });
  p.show(note());
  const dismiss = p.list.all('button').find((b) => b.textContent === 'Dismiss');
  await dismiss.onclick();
  assert.equal(p.els['notifications-status'].textContent, 'phone is away');
  assert.equal(dismiss.disabled, false);
  works = true;
  await dismiss.onclick();
  assert.equal(p.els['notifications-status'].textContent, '');
});

test('an SMS link for a device with no Messages tab opens the notification', async () => {
  const o = open({ hash: '#conversation=a/0%7Capp%2Fx', threads: [{ thread_id: 3, name: 'Ann', addresses: [{ address: '+1' }] }],
    answer: () => ({ data: { notifications: [note({ title: 'Ann' })] } }) });
  o.document.getElementById('tab-sms').hidden = true;
  o.ctx.openLinked([{ id: 'a' }]);
  await new Promise(setImmediate);
  assert.deepEqual([o.seen.tabs, o.seen.threads], [['notifications'], []]);
  assert.equal(vm.runInContext('linkedNote', o.ctx), 'a/0|app/x');
});
