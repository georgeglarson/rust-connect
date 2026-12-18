// The clipboard buttons, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('async function reportClipboard(');
const section = page.slice(start, page.indexOf('async function sendNotification(', start));

function open(answer) {
  const result = { textContent: '' };
  const asked = [];
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'a',
    document: { getElementById: () => result },
    fetchAPI: async (...request) => { asked.push(request); return answer(ctx); },
  });
  vm.runInContext(sayInSource, ctx);
  vm.runInContext(`${section}; globalThis.send = sendClipboard; globalThis.take = takeClipboard;`, ctx);
  return { ctx, result, asked };
}

test('what was copied goes to the open device', async () => {
  const { ctx, result, asked } = open(() => ({ data: { sent: true } }));
  await ctx.send();
  assert.equal(JSON.stringify(asked), '[["POST","/devices/a/clipboard",{}]]');
  assert.equal(result.textContent, 'Sent to this device.');
});

test('taking says whether it is on the clipboard here', async () => {
  for (const [on_clipboard, said] of [[true, /is on your clipboard/], [false, /no clipboard/]]) {
    const { ctx, result, asked } = open(() => ({ data: { content: 'x', on_clipboard } }));
    await ctx.take();
    assert.equal(asked[0][1], '/devices/a/clipboard/take');
    assert.match(result.textContent, said);
  }
});

test('a refusal is shown, and only at the device it is about', async () => {
  const refuse = () => { throw new Error('This device takes no files'); };
  const here = open(refuse);
  await here.ctx.send();
  assert.equal(here.result.textContent, 'This device takes no files');
  const left = open((ctx) => { ctx.currentDeviceId = 'b'; return refuse(); });
  await left.ctx.send();
  assert.equal(left.result.textContent, '');
  left.ctx.currentDeviceId = null;
  await left.ctx.send();
  assert.equal(left.asked.length, 1);
});
