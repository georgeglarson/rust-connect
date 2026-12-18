// Locking another computer, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Locking ---');
const section = page.slice(start, page.indexOf('// --- This computer ---', start));

const laptop = {
  id: 'a', state: 'connected', pair_state: 'paired',
  incoming_capabilities: ['kdeconnect.lock', 'kdeconnect.lock.request'],
};

function open(answer) {
  const button = { style: {}, textContent: '' };
  const status = { textContent: '' };
  const seen = { asked: [] };
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'a',
    fetchAPI: async (method, path, body) => {
      seen.asked.push([method, path, body?.action]);
      return { data: await answer(method) };
    },
    document: { getElementById: (id) => (id === 'core-status' ? status : button) },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  return { ctx, button, status, seen, isLocked: () => vm.runInContext('deviceLocked', ctx) };
}

test('the button does the opposite of how the computer is', async () => {
  let locked = true;
  const p = open(() => ({ is_locked: locked }));
  await p.ctx.offerLock(laptop);
  assert.equal(p.button.style.display, '');
  assert.match(p.button.textContent, /^Unlock/);
  await p.ctx.lockDevice(!p.isLocked());
  assert.deepEqual(p.seen.asked.at(-1), ['POST', '/devices/a/lock', 'unlock']);
  p.ctx.showLocked(false);
  assert.match(p.button.textContent, /^Lock/);
  await p.ctx.lockDevice(!p.isLocked());
  assert.equal(p.seen.asked.at(-1)[2], 'lock');
  locked = null;
  await p.ctx.offerLock(laptop);
  assert.match(p.button.textContent, /^Lock/, 'not known');
});

test('a phone, one that is away and one that is not paired have no button', async () => {
  const p = open(() => assert.fail('asked'));
  for (const not of [{ incoming_capabilities: ['kdeconnect.ping'] }, { state: 'disconnected' }, { pair_state: 'none' }]) {
    await p.ctx.offerLock({ ...laptop, ...not });
    assert.equal(p.button.style.display, 'none');
  }
});

test('an answer about a device that is not shown any more changes nothing', async () => {
  const p = open(() => { p.ctx.currentDeviceId = 'b'; return { is_locked: true }; });
  p.ctx.showLocked(false);
  await p.ctx.offerLock(laptop);
  assert.match(p.button.textContent, /^Lock/);
});

test('what is known of one computer is not done to the next', async () => {
  let answer = () => ({ is_locked: true });
  const p = open(() => answer());
  await p.ctx.offerLock(laptop);
  assert.match(p.button.textContent, /^Unlock/);
  p.ctx.currentDeviceId = 'b';
  let reply;
  answer = () => new Promise((resolve) => { reply = resolve; });
  const asking = p.ctx.offerLock({ ...laptop, id: 'b' });
  assert.match(p.button.textContent, /^Lock/, 'until it answers');
  // It says so itself before the answer is here.
  p.ctx.showLocked(true);
  reply({ is_locked: false });
  await asking;
  assert.match(p.button.textContent, /^Unlock/);
});

test('the button goes with the device it is about', async () => {
  const page_ = page.slice(page.indexOf('function selectDevice('));
  assert.match(page_.slice(0, 200), /withdrawLock\(\);/);
  const p = open(() => ({ is_locked: true }));
  await p.ctx.offerLock(laptop);
  p.ctx.withdrawLock();
  assert.equal(p.button.style.display, 'none');
});

test('the newest of two answers counts', async () => {
  const replies = [];
  const p = open(() => new Promise((resolve) => replies.push(resolve)));
  const both = [p.ctx.offerLock(laptop), p.ctx.offerLock(laptop)];
  replies[0]({ is_locked: null });
  await both[0];
  replies[1]({ is_locked: true });
  await both[1];
  assert.match(p.button.textContent, /^Unlock/);
});

test('what was known before it went away is not known when it is back', async () => {
  let answer = () => ({ is_locked: true });
  const p = open(() => answer());
  await p.ctx.offerLock(laptop);
  let late;
  answer = () => new Promise((resolve) => { late = resolve; });
  const before = p.ctx.offerLock(laptop);
  await p.ctx.offerLock({ ...laptop, state: 'disconnected' });
  late({ is_locked: true });
  vm.runInContext('deviceLocked = false', p.ctx);
  await before;
  assert.equal(p.isLocked(), false);
  answer = () => { throw new Error('no answer'); };
  await p.ctx.offerLock(laptop);
  assert.match(p.button.textContent, /^Lock/);
});

test('why it could not be asked is said', async () => {
  const p = open(() => { throw new Error('The plugin is turned off'); });
  await p.ctx.lockDevice(true);
  assert.equal(p.status.textContent, 'The plugin is turned off');
});
