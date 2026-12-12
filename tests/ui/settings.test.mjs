// The Settings tab, run against the function in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

function open(fetchAPI) {
  const els = {};
  const ctx = vm.createContext({
    currentDeviceId: 'a', settingsSeq: 0,
    fetchAPI,
    document: { getElementById: (id) => (els[id] ??= {}) },
  });
  const start = page.indexOf('async function saveSettings(');
  const end = page.indexOf('async function refreshDeviceState(');
  vm.runInContext(page.slice(start, end), ctx);
  return { ctx, els, save: ctx.saveSettings };
}
const settings = (o) => ({ data: { receive_folder: null, clipboard_send: true, clipboard_send_passwords: true, ...o } });

test('the tab shows what the daemon holds', async () => {
  const { els, save } = open(async (method, path) => {
    assert.deepEqual([method, path], ['GET', '/devices/a/settings']);
    return settings({ receive_folder: '/data/s21', clipboard_send: false });
  });
  await save(null);
  assert.equal(els['setting-folder'].value, '/data/s21');
  assert.equal(els['setting-clipboard'].checked, false);
  assert.equal(els['setting-passwords'].disabled, true, 'nothing is sent, so nothing to choose');
});

test('a refused folder says why and stays to be corrected', async () => {
  const { els, save } = open(async () => { throw new Error('cannot write to "/x"'); });
  els['setting-folder'] = { value: '/x' };
  await save({ receive_folder: '/x' });
  assert.equal(els['settings-status'].textContent, 'cannot write to "/x"');
  assert.equal(els['setting-folder'].value, '/x');
});

test('a box that was not saved goes back', async () => {
  const { els, save } = open(async (method) => {
    if (method === 'PUT') throw new Error('no');
    return settings();
  });
  els['setting-passwords'] = { checked: false };
  await save({ clipboard_send_passwords: false });
  assert.equal(els['setting-passwords'].checked, true);
  assert.equal(els['settings-status'].textContent, 'no');
});

test('an answer for another phone is not shown', async () => {
  let answer;
  const { ctx, els, save } = open(() => new Promise((f) => { answer = f; }));
  const loading = save(null);
  ctx.currentDeviceId = 'b';
  answer(settings({ receive_folder: '/data/a' }));
  await loading;
  assert.equal(els['setting-folder'], undefined);
});
