// Web page SMS logic, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs` (CI runs it; Node 22 needs the glob). Each function is cut out of
// src/api/ui/index.html by name and run with stubs for what it calls.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, red, markup } from './world.mjs';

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

test('the thread list reads every page, not just the first 50', async () => {
  const all = Array.from({ length: 564 }, (_, i) => ({ thread_id: i }));
  const asked = [];
  const fetchAPI = async (method, path) => {
    asked.push(path);
    const u = new URL(path, 'http://x');
    const page = Number(u.searchParams.get('page') || 1);
    const limit = Number(u.searchParams.get('limit') || 50);
    const threads = all.slice((page - 1) * limit, page * limit);
    return { status: 'ok', data: { threads, total: all.length, page, limit } };
  };
  const { loadAllSmsThreads } = load(['loadAllSmsThreads'], { fetchAPI, currentDeviceId: 'd' });
  const { threads } = await loadAllSmsThreads();
  assert.equal(threads.length, 564);
  assert.deepEqual(JSON.parse(JSON.stringify(threads.map(t => t.thread_id))), all.map(t => t.thread_id));
  assert.equal(asked.length, 3, `564 threads at 200 a page: ${asked.join(" ")}`);
});

test('an empty list stops after one request', async () => {
  let calls = 0;
  const fetchAPI = async () => { calls++; return { data: { threads: [], total: 0 } }; };
  const { loadAllSmsThreads } = load(['loadAllSmsThreads'], { fetchAPI, currentDeviceId: 'd' });
  assert.equal((await loadAllSmsThreads()).threads.length, 0);
  assert.equal(calls, 1);
});

test('SMS times are milliseconds', () => {
  const { smsTime } = load(['smsTime'], {});
  const ms = 1797006878690; // a real S21 date, 2026-12-11
  assert.equal(smsTime(ms), new Date(ms).toLocaleString());
  assert.equal(smsTime(0), '');
  assert.equal(smsTime('junk'), '');
});

const between = (from, to) => page.slice(page.indexOf(from), page.indexOf(to));

function element(kind) {
  const listeners = {};
  return {
    kind, style: {}, kids: [], text: '', value: '', scrollTop: 0, scrollHeight: 0, clientHeight: 0,
    get children() { return this.kids; },
    append(...c) { this.kids.push(...c); },
    appendChild(c) { this.kids.push(c); return c; },
    prepend(...c) { this.kids.unshift(...c); },
    replaceChildren(...c) { this.kids = c; this.text = ''; },
    set textContent(t) { this.text = t; this.kids = []; },
    get textContent() { return this.text + this.kids.map((k) => k.textContent).join('|'); },
    all(kind) { return this.kids.flatMap((k) => [...(k.kind === kind ? [k] : []), ...(k.all?.(kind) || [])]); },
    addEventListener(name, f) { listeners[name] = f; },
    setAttribute(name, value) { this[name] = value; },
    key(key) { return listeners.keydown({ key, preventDefault() {} }); },
    click(e = {}) { return listeners.click(e); },
    classList: { add() {}, remove() {} }, focus() {}, scrollIntoView() {}, showModal() { this.isOpen = true; },
  };
}

// The page's messages over a fake DOM, with what they call.
function smsPage(answer, more = {}) {
  const els = {};
  const noSims = async () => ({ data: { sims: [] } });
  const fetchAPI = (method, path, body) => (!more.sims && path.endsWith('/connectivity') ? noSims() : answer(method, path, body));
  const ctx = vm.createContext({
    tr,
    document: {
      getElementById: (id) => (els[id] ??= element('div')),
      createElement: element, createTextNode: (text) => ({ textContent: text }),
      querySelectorAll: () => [],
    },
    fetchAPI, API_BASE: '/api/v1', apiKey: 'key', currentDeviceId: 'phone-a', awayDevices: new Set(), paneResets: 0, linkedNote: null,
    openSmsThreadId: null, smsThreadNames: {}, smsListSeq: 0, smsThreadSeq: 0, smsListShown: 0, smsThreadShown: 0,
    smsThreadShownId: null, smsThreads: [], smsContacts: [], smsContactsOld: false, smsPhotos: new Map(),
    smsRecipients: null, smsFiles: [], smsSending: [], smsMessages: [], smsDrafts: new Map(), smsSeen: new Map(),
    console: { warn() {} }, logEvent() {}, clearTimeout() {}, setTimeout() {},
    URL: { createObjectURL: (blob) => `blob:${blob.name}`, revokeObjectURL: (url) => ctx.revoked.push(url) }, revoked: [],
    TABS: [], knownDevices: [], applyTabs() {}, loadDevices() {}, refreshDeviceState() {}, resetDevicePanes() {}, resetSettings() {}, withdrawLock() {},
    ...more,
  });
  vm.runInContext(sayInSource, ctx);
  vm.runInContext(between('// --- Messages ---', '// --- Media ---') + cut('refreshData') + cut('selectDevice'), ctx);
  // The list as drawn, unless a test looks at what was to be drawn.
  ctx.renderPluginData = (plugin, data) => {
    ctx.rendered = data;
    ctx.smsThreads = data.threads;
    ctx.renderSmsList();
    ctx.openSentConversation();
  };
  return { ctx, els, el: ctx.document.getElementById, run: (code) => vm.runInContext(code, ctx) };
}
const plain = (value) => JSON.parse(JSON.stringify(value));

test('switching phones closes the open thread and forgets what was the other phone\'s', () => {
  const { ctx, els, run } = smsPage(async () => ({ data: {} }));
  Object.assign(ctx, { openSmsThreadId: 42, smsThreadNames: { 42: 'Brother' }, smsThreads: [{ thread_id: 42 }] });
  ctx.smsPhotos.set('7', 'blob:x');
  ctx.document.getElementById('sms-msg').value = 'half a message';
  run("renderSmsList(); selectDevice('phone-b')");
  assert.equal(ctx.openSmsThreadId, null, 'thread from the other phone still open');
  assert.deepEqual(plain([ctx.smsThreadNames, ctx.smsThreads, [...ctx.smsDrafts], ctx.smsContactsOld]), [{}, [], [], true]);
  assert.deepEqual(plain(ctx.revoked), ['blob:x']);
  assert.equal(els['sms-thread-detail'].style.display, 'none');
  assert.deepEqual(els['sms-threads'].children, [], 'phone A rows still listed');
});

test('a slow reply for an earlier thread does not paint over the open one', async () => {
  const replies = {};
  const fetchAPI = (m, path) => {
    if (m === 'POST') return Promise.resolve({});
    return new Promise(r => { replies[path] = r; });
  };
  const { ctx, els } = smsPage(fetchAPI);
  const first = vm.runInContext('viewSmsThread(1)', ctx);
  const second = vm.runInContext('viewSmsThread(2)', ctx);
  replies['/devices/phone-a/sms/threads/2']({ data: { messages: [{ body: 'two', date: 1 }] } });
  await second;
  replies['/devices/phone-a/sms/threads/1']({ data: { messages: [{ body: 'one', date: 1 }, { body: 'one b', date: 2 }] } });
  await first;
  assert.match(els['sms-thread-title'].textContent, /\(1 messages\)/, els['sms-thread-title'].textContent);
});

test('a list that finishes after a switch to another phone is dropped', async () => {
  const asked = [];
  const fetchAPI = async (m, path) => {
    asked.push(path);
    const page = Number(new URL(path, 'http://x').searchParams.get('page'));
    if (page === 1) vm.runInContext("currentDeviceId = 'phone-b'", ctx); // switch mid-load
    return { data: { threads: [{ thread_id: page }], total: 3 } };
  };
  const { ctx } = smsPage(fetchAPI);
  await vm.runInContext("refreshData('sms')", ctx);
  assert.deepEqual(asked.map(p => p.split('?')[0]), Array(3).fill('/devices/phone-a/sms/threads'),
    'all pages from the phone the load started on: ' + asked.join(' '));
  assert.equal(ctx.rendered, undefined, 'rendered phone A\'s list while phone B is selected');
});

test('of two overlapping list loads for one phone, the newer wins', async () => {
  const gates = [];
  let call = 0;
  const fetchAPI = (m, path) => {
    const n = ++call;
    return new Promise(r => gates.push(() => r({ data: { threads: [{ thread_id: n }], total: 1 } })));
  };
  const { ctx } = smsPage(fetchAPI);
  const older = vm.runInContext("refreshData('sms')", ctx);
  const newer = vm.runInContext("refreshData('sms')", ctx);
  gates[1](); await newer;
  gates[0](); await older;
  assert.equal(ctx.rendered.threads[0].thread_id, 2, 'the older load painted over the newer');
});

test('switching phones while a thread loads leaves the pane closed and asks the old phone only', async () => {
  const asked = [];
  let release;
  const fetchAPI = (m, path) => {
    asked.push(`${m} ${path}`);
    if (m === 'GET') return new Promise(r => { release = () => r({ data: { messages: [] } }); });
    return Promise.resolve({});
  };
  const { ctx, els } = smsPage(fetchAPI);
  const opening = vm.runInContext('viewSmsThread(42)', ctx);
  vm.runInContext("currentDeviceId = 'phone-b'; openSmsThreadId = null; document.getElementById('sms-thread-detail').style.display = 'none'", ctx);
  release(); await opening;
  assert.equal(els['sms-thread-detail'].style.display, 'none', 'the pane reopened on the other phone');
  assert.ok(!asked.some(a => a.includes('phone-b')), 'asked the new phone: ' + asked.join(' | '));
  assert.ok(asked.includes('POST /devices/phone-a/sms/threads/42/request'), asked.join(' | '));
});

test('a stale thread failure does not replace what is shown', async () => {
  let fail;
  const fetchAPI = (m, path) => m === 'POST' ? Promise.resolve({}) :
    path.endsWith('/1') ? new Promise((_, j) => { fail = () => j(new Error('slow and failed')); }) :
    Promise.resolve({ data: { messages: [{ body: 'two', date: 1 }] } });
  const { ctx, els } = smsPage(fetchAPI);
  const first = vm.runInContext('viewSmsThread(1)', ctx);
  await vm.runInContext('viewSmsThread(2)', ctx);
  fail(); await first;
  assert.match(els['sms-thread-title'].textContent, /\(1 messages\)/, els['sms-thread-title'].textContent);
});

test('an oversized thumbnail is not turned into an image', async () => {
  const big = 'A'.repeat(600 * 1024);
  const fetchAPI = async () => ({ data: { messages: [{ body: '', date: 1, attachments: [
    { mime_type: 'image/jpeg', encoded_thumbnail: big }, { mime_type: 'image/png', encoded_thumbnail: 'iVBORw0KGgo=' }] }] } });
  const { ctx, els } = smsPage(fetchAPI);
  vm.runInContext('openSmsThreadId = 5', ctx);
  await vm.runInContext('renderSmsThread(5)', ctx);
  const imgs = els['sms-thread-messages'].all('img').map((img) => img.src);
  assert.equal(imgs.length, 1, 'images: ' + imgs.map(s => s.length).join(','));
  assert.equal(imgs[0], 'data:image/png;base64,iVBORw0KGgo=', 'the small thumbnail is the one shown');
});

test('two loads of the same open thread: the newer one stays', async () => {
  const gates = [];
  const fetchAPI = (m, path) => m === 'POST' ? Promise.resolve({}) :
    new Promise(r => gates.push(r));
  const { ctx, els } = smsPage(fetchAPI);
  const opening = vm.runInContext('viewSmsThread(42)', ctx);          // first load: slow
  const update = vm.runInContext('renderSmsThread(42)', ctx);          // live update: fast
  gates[1]({ data: { messages: Array.from({ length: 50 }, (_, i) => ({ body: 'm' + i, date: i + 1 })) } });
  await update;
  gates[0]({ data: { messages: [{ body: 'old', date: 1 }] } });
  await opening;
  assert.match(els['sms-thread-title'].textContent, /\(50 messages\)/, els['sms-thread-title'].textContent);
});

test('a thread reply after the phone is deselected is not painted', async () => {
  let release;
  const fetchAPI = (m) => m === 'POST' ? Promise.resolve({}) :
    new Promise(r => { release = () => r({ data: { messages: [{ body: 'late', date: 1 }] } }); });
  const { ctx, els } = smsPage(fetchAPI);
  const opening = vm.runInContext('viewSmsThread(42)', ctx);
  vm.runInContext('currentDeviceId = null', ctx); // the device list dropped the phone
  release(); await opening;
  const shown = JSON.stringify(els['sms-thread-messages'].children.map(c => c.children?.map(x => x.textContent) ?? c.textContent));
  assert.ok(!shown.includes('late'), 'painted after the phone went away: ' + shown);
});

test('opening a thread never shows the previous thread while it loads', async () => {
  let release;
  const fetchAPI = (m, path) => m === 'POST' ? Promise.resolve({}) :
    path.endsWith('/1') ? Promise.resolve({ data: { messages: [{ body: 'one', date: 1 }] } }) :
    new Promise(r => { release = r; });
  const { ctx, els } = smsPage(fetchAPI);
  await vm.runInContext('viewSmsThread(1)', ctx);
  assert.equal(els['sms-thread-messages'].children.length, 1);
  const second = vm.runInContext('viewSmsThread(2)', ctx);
  const shown = JSON.stringify(els['sms-thread-messages'].children.map(c => c.children?.map(x => x.textContent)));
  assert.ok(!shown.includes('one'), 'thread 1 still on screen while 2 loads: ' + shown);
  assert.ok(!/\(1 messages\)/.test(els['sms-thread-title'].textContent), els['sms-thread-title'].textContent);
  release({ data: { messages: [] } }); await second;
});

test('a newer list load that fails does not throw away an older one that works', async () => {
  const gates = [];
  const fetchAPI = () => new Promise((res, rej) => gates.push({ res, rej }));
  const { ctx } = smsPage(fetchAPI);
  const older = vm.runInContext("refreshData('sms')", ctx);
  const newer = vm.runInContext("refreshData('sms')", ctx);
  gates[1].rej(new Error('HTTP 500')); await newer;
  gates[0].res({ data: { threads: [{ thread_id: 7 }], total: 1 } }); await older;
  assert.equal(ctx.rendered?.threads?.[0]?.thread_id, 7, 'the working list was dropped');
});

test('a failed live update keeps the conversation on screen', async () => {
  let n = 0;
  const fetchAPI = (m) => m === 'POST' ? Promise.resolve({}) :
    (++n === 1 ? Promise.resolve({ data: { messages: [{ body: 'kept', date: 1 }] } }) : Promise.reject(new Error('HTTP 500')));
  const { ctx, els } = smsPage(fetchAPI);
  await vm.runInContext('viewSmsThread(9)', ctx);
  await vm.runInContext('renderSmsThread(9)', ctx);
  assert.match(els['sms-thread-title'].textContent, /\(1 messages\)/, els['sms-thread-title'].textContent);
  const shown = JSON.stringify(els['sms-thread-messages'].children.map(c => c.children?.map(x => x.textContent) ?? c.textContent));
  assert.ok(shown.includes('kept') && !shown.includes('HTTP 500'), 'messages replaced: ' + shown);
});

test('a newer thread load that fails lets an older good reply paint', async () => {
  const gates = [];
  const fetchAPI = (m) => m === 'POST' ? Promise.resolve({}) : new Promise((res, rej) => gates.push({ res, rej }));
  const { ctx, els } = smsPage(fetchAPI);
  const opening = vm.runInContext('viewSmsThread(9)', ctx);
  const update = vm.runInContext('renderSmsThread(9)', ctx);
  gates[1].rej(new Error('HTTP 500')); await update;
  gates[0].res({ data: { messages: [{ body: 'a', date: 1 }, { body: 'b', date: 2 }] } }); await opening;
  assert.match(els['sms-thread-title'].textContent, /\(2 messages\)/, els['sms-thread-title'].textContent);
});

test('a load abandoned by close and reopen never paints', async () => {
  const gates = [];
  const fetchAPI = (m) => m === 'POST' ? Promise.resolve({}) : new Promise((res, rej) => gates.push({ res, rej }));
  const { ctx, els } = smsPage(fetchAPI);
  const first = vm.runInContext('viewSmsThread(1)', ctx);
  vm.runInContext('closeSmsThread()', ctx);
  const again = vm.runInContext('viewSmsThread(1)', ctx);
  gates[0].res({ data: { messages: [{ body: 'from before close', date: 1 }] } }); await first;
  assert.match(els['sms-thread-title'].textContent, /^(?!.*messages\))/, 'abandoned load painted: ' + els['sms-thread-title'].textContent);
  gates[1].res({ data: { messages: [] } }); await again;
});

test('a list abandoned by switching away and back never paints', async () => {
  const gates = [];
  const fetchAPI = () => new Promise(r => gates.push(r));
  const { ctx } = smsPage(fetchAPI);
  const old = vm.runInContext("refreshData('sms')", ctx);
  vm.runInContext("currentDeviceId = 'phone-b'; resetSmsView(); currentDeviceId = 'phone-a'; resetSmsView()", ctx);
  gates[0]({ data: { threads: [{ thread_id: 1 }], total: 1 } }); await old;
  assert.equal(ctx.rendered, undefined, 'the pre-switch list came back');
});

test('an older failure does not paint while a newer load of the thread is running', async () => {
  const gates = [];
  const fetchAPI = (m) => m === 'POST' ? Promise.resolve({}) : new Promise((res, rej) => gates.push({ res, rej }));
  const { ctx, els } = smsPage(fetchAPI);
  const opening = vm.runInContext('viewSmsThread(9)', ctx);
  const update = vm.runInContext('renderSmsThread(9)', ctx);
  gates[0].rej(new Error('HTTP 500')); await opening;
  const shown = JSON.stringify(els['sms-thread-messages'].children.map(c => c.textContent));
  assert.ok(!shown.includes('HTTP 500'), 'older failure painted while newer load runs: ' + shown);
  gates[1].res({ data: { messages: [] } }); await update;
});

// --- Writing ---

const brother = { uid: '1', name: 'Brother', phoneNumbers: ['+1 (555) 000-0001'], emails: [] };
const ann = { uid: '2', name: 'Ann', phoneNumbers: ['555-000-0002', '555-000-0003'], emails: ['ann@example.com'] };
const thread = (more) => ({ thread_id: 5, date: 100, addresses: [{ address: '5550000001' }], snippet: 'hi', ...more });

// A phone with conversation 5, that takes what is sent.
function phone(more = {}) {
  const sent = [];
  const answers = { connectivity: { sims: [] }, messages: [], threads: [], ...more };
  const fetchAPI = async (method, path, body) => {
    if (method !== 'GET') sent.push([method, path, plain(body ?? null)]);
    if (path.endsWith('/send') && answers.refuses) throw new Error(answers.refuses);
    if (path.endsWith('/connectivity')) return { data: answers.connectivity };
    if (/threads\?/.test(path)) return { data: { threads: answers.threads, total: answers.threads.length } };
    return { data: { messages: answers.messages, contacts: answers.contacts || [] } };
  };
  const o = smsPage(fetchAPI, {
    sims: true,
    smsContacts: [brother, ann], smsThreads: [thread()],
    FileReader: class {
      readAsDataURL(file) { this.result = `data:${file.type};base64,${file.data}`; queueMicrotask(() => this.onload()); }
    },
  });
  const sends = () => sent.filter(([method, path]) => method === 'POST' && path.endsWith('/send')).map(([, , body]) => body);
  return { ...o, answers, sent, sends, write: (text) => { o.el('sms-msg').value = text; return o.ctx.sendSms(); } };
}

test('a message goes to the open conversation, and shows until the phone has sent it', async () => {
  const o = phone();
  await o.ctx.viewSmsThread(5);
  await o.write('on my way');
  assert.deepEqual(o.sends(), [{ messageBody: 'on my way', threadId: 5 }]);
  const shown = () => o.els['sms-thread-messages'].textContent;
  assert.match(shown(), /on my way\|given to the phone/);
  assert.equal(o.els['sms-msg'].value, '');

  // The same words from earlier, or from the other side, are not it.
  o.answers.messages = [{ body: 'on my way', date: 90, type: 2 }, { body: 'on my way', date: 110, type: 1 }];
  await o.ctx.renderSmsThread(5);
  assert.match(shown(), /given to the phone/);
  o.answers.messages.push({ body: 'on my way', date: 120, type: 2 });
  await o.ctx.renderSmsThread(5);
  assert.doesNotMatch(shown(), /given to the phone/);
});

test('a message that is not taken stays, and one being written is not lost', async () => {
  const o = phone({ refuses: 'Not connected' });
  await o.ctx.viewSmsThread(5);
  await o.write('keep me');
  assert.equal(o.els['sms-msg'].value, 'keep me');
  assert.equal(o.els['sms-status'].textContent, 'Not connected');
  assert.doesNotMatch(o.els['sms-thread-messages'].textContent, /keep me/);

  o.answers.refuses = null;
  const sending = o.write('first');
  await o.write('second');
  assert.equal(o.sends().length, 2, 'one at a time');
  await sending;
  assert.equal(o.els['sms-msg'].value, 'second', 'written meanwhile');
  await o.write('  ');
  assert.equal(o.sends().length, 2, 'nothing to send');
});

test('what is being written stays with its conversation', async () => {
  const o = phone();
  await o.ctx.viewSmsThread(5);
  o.el('sms-msg').value = 'to five';
  o.ctx.addSmsFiles([{ name: 'a.jpg' }]);
  await o.ctx.viewSmsThread(6);
  assert.deepEqual([o.el('sms-msg').value, o.ctx.smsFiles.length], ['', 0]);
  o.ctx.newSms();
  await o.ctx.viewSmsThread(5);
  assert.deepEqual([o.el('sms-msg').value, o.ctx.smsFiles.length], ['to five', 1]);
  // A new one also keeps who it is for.
  o.ctx.newSms();
  o.el('sms-to').value = '22333';
  o.ctx.addSmsRecipient();
  o.el('sms-msg').value = 'to them';
  await o.ctx.viewSmsThread(5);
  o.ctx.newSms();
  assert.equal(o.els['sms-recipients'].textContent, '22333 ✕');
  assert.equal(o.el('sms-msg').value, 'to them');
});

test('a new message goes to people by name or number', async () => {
  const o = phone();
  o.ctx.newSms();
  const add = (text) => { o.el('sms-to').value = text; return o.ctx.addSmsRecipient(); };
  await o.write('hello');
  assert.equal(o.els['sms-status'].textContent, 'Who is it for?');
  assert.equal(add('Ann'), false, 'which of the two');
  assert.equal(add('Nobody'), false);
  assert.ok(add('Ann <555-000-0003>') && add('brother') && add('(555) 000 0001'));
  assert.equal(o.els['sms-recipients'].textContent, 'Ann ✕|Brother ✕');
  // Typed and not added is meant too.
  o.el('sms-to').value = '22333';
  await o.write('hello');
  assert.deepEqual(o.sends(), [{ messageBody: 'hello', addresses: ['555-000-0003', '+1 (555) 000-0001', '22333'] }]);
  await o.els['sms-recipients'].kids[0].click();
  assert.equal(o.els['sms-recipients'].textContent, 'Brother ✕|22333 ✕');
});

test('who is added while it is sent does not get it', async () => {
  const o = phone();
  o.ctx.newSms();
  o.el('sms-to').value = 'Brother';
  o.ctx.addSmsFiles([{ name: 'a.png', type: 'image/png', data: 'QQ==' }]);
  const sent = o.write('hello');
  o.el('sms-to').value = '22333';
  assert.ok(o.ctx.addSmsRecipient());
  await sent;
  assert.deepEqual(o.sends()[0].addresses, ['+1 (555) 000-0001']);
  assert.equal(o.els['sms-status'].textContent, '');
});

test('a new conversation opens once the phone has it', async () => {
  const o = phone();
  o.ctx.newSms();
  o.el('sms-to').value = 'Brother';
  await o.write('hello');
  o.answers.threads = [thread()];
  await o.ctx.refreshData('sms');
  assert.equal(o.ctx.openSmsThreadId, null, 'as it was before');
  o.answers.threads = [thread({ thread_id: 9, date: 300, addresses: [{ address: '22333' }] }), thread({ date: 200 })];
  await o.ctx.refreshData('sms');
  assert.equal(o.ctx.openSmsThreadId, 5);
  assert.match(o.els['sms-thread-messages'].textContent, /hello/);
});

test('a new conversation does not take the place of what is read meanwhile', async () => {
  const o = phone();
  o.ctx.newSms();
  o.el('sms-to').value = 'Brother';
  await o.write('hello');
  await o.ctx.viewSmsThread(6);
  o.answers.threads = [thread({ date: 200 })];
  await o.ctx.refreshData('sms');
  assert.equal(o.ctx.openSmsThreadId, 6);
  await o.ctx.viewSmsThread(5);
  assert.match(o.els['sms-thread-messages'].textContent, /hello/);
});

test('too much is refused before it is read', async () => {
  const o = phone();
  await o.ctx.viewSmsThread(5);
  o.ctx.addSmsFiles([{ name: 'a', size: 11 << 20 }, { name: 'b', size: 11 << 20 }]);
  await o.write('');
  assert.match(o.els['sms-status'].textContent, /20 MB/);
  assert.equal(o.sends().length, 0);
});

test('a conversation opens with the keys of a button', () => {
  const o = phone();
  const opened = [];
  o.ctx.viewSmsThread = (id) => opened.push(id);
  const row = o.ctx.smsThreadRow(thread(), 'Brother', '1');
  assert.equal(row.role, 'button');
  for (const key of ['a', 'Enter', ' ']) row.key(key);
  assert.deepEqual(opened, [5, 5]);
});

test('files go along', async () => {
  const o = phone();
  await o.ctx.viewSmsThread(5);
  o.ctx.addSmsFiles([{ name: 'a.png', type: 'image/png', data: 'QQ==' }]);
  o.ctx.addSmsFiles([{ name: 'b', type: '', data: 'Qg==' }, { name: 'c', type: '', data: '' }]);
  await o.els['sms-files'].kids[2].click();
  await o.write('');
  assert.deepEqual(o.sends()[0].attachments, [
    { fileName: 'a.png', mimeType: 'image/png', base64EncodedFile: 'QQ==' },
    { fileName: 'b', mimeType: 'application/octet-stream', base64EncodedFile: 'Qg==' },
  ]);
  assert.match(o.els['sms-thread-messages'].textContent, /Files: 2/);
  assert.equal(o.els['sms-files'].kids.length, 0);
});

test('with two SIMs there is a choice, which starts with the conversation\'s', async () => {
  const sims = [{ id: 3, name: 'Home' }, { id: 4 }];
  const o = phone({ connectivity: { sims } });
  o.ctx.smsThreads = [thread({ subscription_id: 4 })];
  const settle = () => new Promise((r) => setImmediate(r));
  const options = () => plain(o.els['sms-sim'].kids.map((k) => [k.value, k.textContent, k.selected]));
  await o.ctx.viewSmsThread(5);
  await settle();
  assert.deepEqual(options(), [[3, 'Home', false], [4, 'SIM 2', true]]);
  o.el('sms-sim').value = '4';
  await o.write('x');
  assert.equal(o.sends()[0].subId, 4);
  o.ctx.newSms();
  await settle();
  assert.deepEqual(options()[0], ['', "The phone's choice", true]);
  sims.pop();
  await o.ctx.viewSmsThread(5);
  await settle();
  assert.equal(o.els['sms-sim'].style.display, 'none');
});

test('the length is counted as the network does', () => {
  const { ctx } = smsPage();
  const of = (text) => plain(ctx.smsLength(text));
  assert.deepEqual(of('a'.repeat(160)), { used: 160, parts: 1, room: 160 });
  assert.deepEqual(of('a'.repeat(161)), { used: 161, parts: 2, room: 306 });
  assert.deepEqual(of('€'), { used: 2, parts: 1, room: 160 });
  assert.deepEqual(of('ж'.repeat(71)), { used: 71, parts: 2, room: 134 });
  assert.equal(of('😀').used, 2);
});

// --- Reading ---

test('conversations are found by name, number and words', () => {
  const { ctx, els, el } = smsPage();
  ctx.smsThreads = [thread({ name: 'Brother' }), thread({ thread_id: 6, snippet: 'Lunch?', addresses: [{ address: '22333' }] })];
  const found = (text) => {
    el('sms-search').value = text;
    ctx.renderSmsList();
    return els['sms-threads'].kids.map((row) => row.textContent.split('|')[0]);
  };
  assert.deepEqual(found(''), ['Brother', '22333']);
  assert.deepEqual(found('broth'), ['Brother']);
  assert.deepEqual(found('0001'), ['Brother']);
  assert.deepEqual(found(' lunch'), ['22333']);
  assert.deepEqual(found('zzz'), ['No conversation found']);
});

test('what was not read stands out until it is seen here', async () => {
  const o = phone({ messages: [{ body: 'hi', date: 100, type: 1 }] });
  const weight = () => (/\bunread\b/.test(o.els['sms-threads'].all('div')[2].className) ? 'bold' : 'normal');
  o.ctx.smsThreads = [thread({ unread: true })];
  o.ctx.renderSmsList();
  assert.equal(weight(), 'bold');
  await o.ctx.viewSmsThread(5);
  assert.equal(weight(), 'normal');
  o.ctx.smsThreads = [thread({ unread: true, date: 101 })];
  o.ctx.renderSmsList();
  assert.equal(weight(), 'bold');
});

test('what was sent from the phone, or could not be, is on the side of what is sent', () => {
  const { ctx } = smsPage();
  // Android's types: inbox, sent, draft, outbox, failed, queued.
  const row = (type) => ctx.smsMessageRow({ body: 'x', date: 1, type }, false);
  assert.deepEqual([1, 2, 3, 4, 5, 6].map((type) => /\bsent\b/.test(row(type).className)), [false, true, false, true, true, true]);
  assert.match(row(5).textContent, /not sent/);
});

test('in a group each message says who wrote it', async () => {
  const both = [{ address: '+15550000001' }, { address: '22333' }];
  const messages = [
    { body: 'a', date: 1, type: 1, addresses: both }, { body: 'b', date: 2, type: 2, addresses: both },
    { body: 'c', date: 3, type: 1, addresses: [...both].reverse() },
  ];
  const o = phone({ messages });
  o.ctx.smsThreads = [thread({ addresses: both })];
  await o.ctx.viewSmsThread(5);
  const names = () => o.els['sms-thread-messages'].all('strong').map((k) => k.textContent);
  assert.deepEqual(names(), ['Brother', '22333']);
  o.ctx.smsThreads = [thread()];
  await o.ctx.renderSmsThread(5);
  assert.deepEqual(names(), []);
});

test('web addresses are links, and nothing else is', () => {
  const { ctx } = smsPage();
  const linked = (text) => {
    const el = element('div');
    ctx.appendLinked(el, text);
    assert.equal(el.textContent.replaceAll('|', ''), text);
    return el.all('a').map((a) => [a.href, a.rel]);
  };
  const rel = 'noopener noreferrer';
  assert.deepEqual(linked('See https://a.example/x?y=1. Or (http://b.example/z)!'), [['https://a.example/x?y=1', rel], ['http://b.example/z', rel]]);
  assert.deepEqual(linked('https://c.example/a_(b)'), [['https://c.example/a_(b)', rel]]);
  assert.deepEqual(linked('javascript:alert(1) <b>file:///etc</b>'), []);
});

test('older messages are asked for, from the oldest shown', async () => {
  const o = phone({ messages: [{ body: 'a', date: 70, type: 1 }, { body: 'b', date: 80, type: 1 }] });
  let later;
  o.ctx.setTimeout = (f) => { later = f; };
  await o.ctx.viewSmsThread(5);
  assert.equal(o.els['sms-older'].style.display, '');
  await o.ctx.olderSms();
  assert.deepEqual(o.sent.at(-1), ['POST', '/devices/phone-a/sms/threads/5/request?before=70', null]);
  later();
  assert.match(o.els['sms-status'].textContent, /nothing older/);
  o.answers.messages = [];
  await o.ctx.viewSmsThread(6);
  assert.equal(o.els['sms-older'].style.display, 'none');
});

test('a message read further up stays where it is when one comes', async () => {
  const o = phone({ messages: [{ body: 'a', date: 1, type: 1 }] });
  const box = o.el('sms-thread-messages');
  Object.assign(box, { scrollHeight: 1000, clientHeight: 300 });
  await o.ctx.viewSmsThread(5);
  assert.equal(box.scrollTop, 1000, 'opens at the newest');
  box.scrollTop = 200;
  await o.ctx.renderSmsThread(5);
  assert.equal(box.scrollTop, 200);
  box.scrollTop = 690;
  await o.ctx.renderSmsThread(5);
  assert.equal(box.scrollTop, 1000, 'at the end, it follows');
});

test('a file opens in full, with the key, and is let go of', async () => {
  const asked = [];
  const o = phone();
  o.ctx.fetch = async (url, options) => {
    asked.push([url, plain(options)]);
    const blob = { name: 'full', type: 'image/jpeg' };
    return asked.length === 1 ? { ok: true, blob: async () => blob }
      : { ok: false, status: 404, json: async () => ({ error: { message: 'It is gone' } }) };
  };
  await o.ctx.viewSmsThread(5);
  const file = { part_id: 12, mime_type: 'image/jpeg', unique_identifier: 'PART_1.jpg' };
  const row = o.ctx.smsFileRow(file);
  assert.equal(row.textContent, 'Open image/jpeg');
  await row.click();
  assert.deepEqual(asked[0], ['/api/v1/devices/phone-a/sms/attachments/12', { headers: { 'X-API-Key': 'key' } }]);
  assert.ok(o.els['sms-viewer'].isOpen);
  assert.equal(o.els['sms-viewer-content'].kids[0].src, 'blob:full');
  assert.equal(o.els['sms-viewer-save'].download, 'PART_1.jpg');
  o.ctx.closeSmsFile();
  assert.deepEqual(plain(o.ctx.revoked), ['blob:full']);
  await row.click();
  assert.equal(o.els['sms-status'].textContent, 'It is gone');
  assert.equal(row.disabled, false);
});

test('people have their pictures, each read once', async () => {
  let read = 0;
  const o = phone();
  o.ctx.fetch = async (url) => { read++; assert.match(url, /contacts\/a%2F1\/photo$/); return { ok: true, blob: async () => ({ name: 'p' }) }; };
  o.ctx.smsContacts = [{ ...brother, uid: 'a/1', hasPhoto: true }];
  o.ctx.renderSmsList();
  o.ctx.renderSmsList();
  await new Promise((r) => setImmediate(r));
  assert.equal(read, 1);
  assert.equal(o.els['sms-threads'].all('img')[0].src, 'blob:p');
});

test('a picture that comes after another phone was chosen is let go of', async () => {
  const o = phone();
  let come;
  o.ctx.fetch = () => new Promise((r) => { come = () => r({ ok: true, blob: async () => ({ name: 'late' }) }); });
  o.ctx.smsContacts = [{ ...brother, hasPhoto: true }];
  o.ctx.renderSmsList();
  const img = o.els['sms-threads'].all('img')[0];
  o.run("selectDevice('phone-b')");
  come();
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(plain(o.ctx.revoked), ['blob:late']);
  assert.equal(img.src, undefined);
});

test('the people are read once, and again when they change', async () => {
  let reads = 0;
  const o = smsPage(async () => { reads++; return { data: { contacts: [brother, { uid: '3', phoneNumbers: ['1'], emails: [] }] } }; }, { smsContactsOld: true });
  o.ctx.smsPhotos.set('1', 'blob:old');
  await o.ctx.loadSmsContacts();
  await o.ctx.loadSmsContacts();
  assert.equal(reads, 1);
  assert.deepEqual([plain(o.ctx.revoked), o.ctx.smsPhotos.size], [['blob:old'], 0]);
  assert.deepEqual(o.els['sms-contacts'].kids.map((k) => k.value), ['Brother <+1 (555) 000-0001>']);
});

test('a conversation can be removed here', async () => {
  const o = phone();
  await o.ctx.viewSmsThread(5);
  await o.ctx.forgetSmsThread();
  assert.deepEqual(o.sent.at(-1).slice(0, 2), ['DELETE', '/devices/phone-a/sms/threads/5']);
  assert.equal(o.ctx.openSmsThreadId, null);
});

test('messages are read also while the phone is away', async () => {
  const o = phone({ threads: [thread()] });
  o.ctx.awayDevices.add('phone-a');
  await o.ctx.refreshData('sms');
  assert.equal(o.els['sms-threads'].kids.length, 1);
  await o.ctx.viewSmsThread(5);
  assert.deepEqual(o.sent, [], 'nobody to ask');
});

test('a message another program wants written is begun here', () => {
  const o = smsPage(async () => ({ data: { sims: [] } }), { opened: [] });
  o.ctx.openTab = (tab) => o.ctx.opened.push(tab);
  o.ctx.writeSms('+1 555, +1556;+1 555,', 'see you');
  assert.deepEqual(plain([o.ctx.opened, o.ctx.smsRecipients]), [['sms'], ['+1 555', '+1556']]);
  assert.equal(o.el('sms-msg').value, 'see you');
  o.ctx.writeSms('+1557');
  assert.deepEqual(plain(o.ctx.smsRecipients), ['+1557']);
  assert.equal(o.el('sms-msg').value, 'see you', 'what was being written is not lost');
});

test('the Messages header has a status line of its own, outside the open conversation', () => {
  const line = markup.match(/<p [^>]*id="sms-list-status"[^>]*>/)?.[0];
  assert.ok(line, 'sms-list-status');
  assert.match(line, /role="status"/);
  assert.match(line, /class="card-status"/);
  const detail = markup.indexOf('id="sms-thread-detail"');
  const end = markup.indexOf('<dialog id="sms-viewer"');
  const at = markup.indexOf('id="sms-list-status"');
  assert.ok(at < detail || at > end, 'not inside #sms-thread-detail');
});

test('a failed ask for the messages is said in that line, in red', async () => {
  const w = world();
  w.run('requestData');
  await w.ctx.requestData('sms');
  assert.equal(w.els['sms-list-status'].textContent, 'it said no');
  assert.ok(red(w.els['sms-list-status']));
  assert.equal(w.els['sms-status']?.textContent ?? '', '');
});

// ---- the review panel's fix wave

test('a failed load of a conversation is red in its own line', async () => {
  const w = world();
  const container = w.node();
  w.els['sms-thread-messages'] = container;
  w.ctx.fetchAPI = async () => { throw new Error('it said no'); };
  Object.assign(w.ctx, { smsThreadShown: 0, smsThreadShownId: null, smsThreadNames: {}, openSmsThreadId: 't' });
  vm.runInContext('let smsThreadSeq = 0, smsThreadShown = 0, smsThreadShownId = null, openSmsThreadId = "t", smsThreadNames = {};', w.ctx);
  w.run('renderSmsThread');
  await w.ctx.renderSmsThread('t');
  const line = container.children[0];
  assert.match(line.textContent, /it said no/);
  assert.ok(red(line));
});

test('a failure on the messages line goes when a conversation opens or closes, or the phone changes', async () => {
  const { ctx, el, run } = smsPage(async () => ({ data: { messages: [] } }));
  const status = el('sms-status');
  const marks = new Set();
  status.classList = { toggle: (name, on) => (on ? marks.add(name) : marks.delete(name)), contains: (name) => marks.has(name) };
  const fail = () => run("setSmsStatus('not sent', true)");
  for (const [what, code] of [['open', 'viewSmsThread(7)'], ['close', 'closeSmsThread()'], ['reset', 'resetSmsView()']]) {
    fail();
    assert.equal(status.textContent, 'not sent');
    await run(code);
    assert.deepEqual([status.textContent, marks.has('error')], ['', false], what);
  }
});

test('a message to write for a device with no Messages tab fills in nothing', () => {
  const o = smsPage(async () => ({ data: { sims: [] } }), { opened: [] });
  o.ctx.openTab = (tab) => o.ctx.opened.push(tab);
  o.el('tab-sms').hidden = true;
  let focused = false;
  o.el('sms-msg').focus = () => { focused = true; };
  o.ctx.writeSms('+1 555', 'see you');
  assert.deepEqual(plain(o.ctx.opened), []);
  assert.equal(o.el('sms-msg').value, '');
  assert.equal(o.ctx.smsRecipients, null);
  assert.equal(focused, false);
});
