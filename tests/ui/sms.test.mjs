// Web page SMS logic, run against the functions in the shipped page.
// `node --test tests/ui/` (CI runs it). Each function is cut out of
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
  const el = () => ({ style: {}, classList: { add() {}, remove() {} }, innerHTML: '', textContent: '' });
  const els = {};
  const document = {
    getElementById: id => (els[id] ??= el()),
    querySelectorAll: () => [],
  };
  const ctx = {
    document, TABS: [], loadDevices() {}, refreshDeviceState() {},
    openSmsThreadId: 42, smsThreadNames: { 42: 'Brother' }, smsRefreshTimer: null,
    clearTimeout() {}, currentDeviceId: 'phone-a',
  };
  const names = ['selectDevice'];
  if (/function resetSmsView\(/.test(page)) names.push('resetSmsView', 'closeSmsThread');
  vm.createContext(ctx);
  vm.runInContext(names.map(cut).join('\n'), ctx);
  document.getElementById('sms-thread-detail').style.display = 'block';
  vm.runInContext("selectDevice('phone-b')", ctx);
  const g = vm.runInContext('({open: openSmsThreadId, names: Object.keys(smsThreadNames).length})', ctx);
  assert.equal(g.open, null, 'thread from the other phone still open');
  assert.equal(g.names, 0, 'names from the other phone kept');
  assert.equal(document.getElementById('sms-thread-detail').style.display, 'none');
});
