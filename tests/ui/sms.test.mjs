// Web page SMS logic, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs` (CI runs it; Node 22 needs the glob). Each function is cut out of
// src/api/ui/index.html by name and run with stubs for what it calls.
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

test('Send posts the names the API takes', async () => {
  let sent;
  const el = { phone: { value: '+15550000001' }, msg: { value: 'hi' } };
  const document = { getElementById: id => (id === 'sms-phone' ? el.phone : el.msg) };
  const fetchAPI = async (m, path, body) => { sent = { m, path, body }; return {}; };
  const { sendSms } = load(['sendSms'], {
    fetchAPI, document, currentDeviceId: 'd', logEvent: () => {}, alert: e => { throw new Error(e); },
  });
  await sendSms();
  assert.equal(sent.path, '/devices/d/sms/send');
  assert.deepEqual(JSON.parse(JSON.stringify(sent.body)), { phoneNumber: '+15550000001', messageBody: 'hi' });
});

test('switching phones closes the open thread and forgets its names', () => {
  const el = () => ({ style: {}, classList: { add() {}, remove() {} }, innerHTML: '', textContent: '', replaceChildren() {}, appendChild() {} });
  const els = {};
  const document = {
    getElementById: id => (els[id] ??= el()),
    querySelectorAll: () => [],
    createElement: () => el(),
  };
  const ctx = {
    document, paneResets: 0, awayDevices: new Set(), TABS: [], loadDevices() {}, refreshDeviceState() {},
    openSmsThreadId: 42, smsThreadNames: { 42: 'Brother' }, smsRefreshTimer: null,
    smsListSeq: 0, smsThreadSeq: 0, clearTimeout() {}, currentDeviceId: 'phone-a', awayDevices: new Set(), paneResets: 0,
    callsSeq: 0, callsShown: 0, callsRefreshTimer: null,
  };
  const names = ['selectDevice', 'resetDevicePanes'];
  if (/function resetSmsView\(/.test(page)) names.push('resetSmsView', 'closeSmsThread', 'clearSmsThreadPane');
  if (/function resetCallsView\(/.test(page)) names.push('resetCallsView');
  vm.createContext(ctx);
  vm.runInContext(names.map(cut).join('\n'), ctx);
  document.getElementById('sms-thread-detail').style.display = 'block';
  ctx.resetSettings = () => {};
  vm.runInContext("selectDevice('phone-b')", ctx);
  const g = vm.runInContext('({open: openSmsThreadId, names: Object.keys(smsThreadNames).length})', ctx);
  assert.equal(g.open, null, 'thread from the other phone still open');
  assert.equal(g.names, 0, 'names from the other phone kept');
  assert.equal(document.getElementById('sms-thread-detail').style.display, 'none');
});

// A context holding the page's SMS functions over a fake DOM, for the
// stale-reply tests below.
function smsPage(fetchAPI) {
  const els = {};
  const mk = () => {
    const e = { style: {}, children: [], textContent: '', className: '',
      appendChild(c) { this.children.push(c); return c; },
      replaceChildren() { this.children = []; },
      addEventListener() {}, set src(v) { this._src = v; }, get src() { return this._src; } };
    return e;
  };
  const ctx = {
    document: { getElementById: id => (els[id] ??= mk()), createElement: () => mk(), createTextNode: t => ({ textContent: t }) },
    fetchAPI, currentDeviceId: 'phone-a', awayDevices: new Set(), paneResets: 0, linkedNote: null, openSmsThreadId: null, smsThreadNames: {},
    smsRefreshTimer: null, smsListSeq: 0, smsThreadSeq: 0, smsListShown: 0, smsThreadShown: 0, smsThreadShownId: null, console: { warn() {} }, clearTimeout() {}, setTimeout() {},
    renderPluginData(plugin, data) { ctx.rendered = data; },
  };
  vm.createContext(ctx);
  vm.runInContext(['smsTime', 'loadAllSmsThreads', 'renderSmsThread', 'viewSmsThread', 'refreshData', 'clearSmsThreadPane', 'closeSmsThread']
    .map(cut).join('\n'), ctx);
  return { ctx, els };
}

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

test('switching phones empties the conversation list', () => {
  const el = () => ({ style: {}, classList: { add() {}, remove() {} }, innerHTML: '', textContent: '',
    children: ['old row'], replaceChildren() { this.children = []; }, appendChild(c) { this.children.push(c); } });
  const els = {};
  const ctx = {
    document: { getElementById: id => (els[id] ??= el()), querySelectorAll: () => [], createElement: () => el() },
    paneResets: 0, awayDevices: new Set(), TABS: [], loadDevices() {}, refreshDeviceState() {}, clearTimeout() {},
    openSmsThreadId: null, smsThreadNames: {}, smsRefreshTimer: null, currentDeviceId: 'phone-a', awayDevices: new Set(), paneResets: 0,
    callsSeq: 0, callsShown: 0, callsRefreshTimer: null,
    smsListSeq: 0, smsThreadSeq: 0,
  };
  vm.createContext(ctx);
  vm.runInContext(['selectDevice', 'resetDevicePanes', 'resetSmsView', 'closeSmsThread', 'clearSmsThreadPane', 'resetCallsView'].map(cut).join('\n'), ctx);
  ctx.resetSettings = () => {};
  vm.runInContext("selectDevice('phone-b')", ctx);
  assert.deepEqual(els['sms-threads'].children, [], 'phone A rows still listed');
});

test('an oversized thumbnail is not turned into an image', async () => {
  const big = 'A'.repeat(600 * 1024);
  const fetchAPI = async () => ({ data: { messages: [{ body: '', date: 1, attachments: [
    { mime_type: 'image/jpeg', encoded_thumbnail: big }, { mime_type: 'image/png', encoded_thumbnail: 'iVBORw0KGgo=' }] }] } });
  const { ctx, els } = smsPage(fetchAPI);
  vm.runInContext('openSmsThreadId = 5', ctx);
  await vm.runInContext('renderSmsThread(5)', ctx);
  const imgs = [];
  const walk = e => { if (e && e._src) imgs.push(e._src); (e?.children || []).forEach(walk); };
  walk(els['sms-thread-messages']);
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
  ctx.document.querySelectorAll = () => [];
  vm.runInContext(cut('resetSmsView'), ctx);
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
