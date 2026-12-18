// The log for a report, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Report ---');
const section = page.slice(start, page.indexOf('async function showAbout', start));

function open(answer = (body) => ({ data: body })) {
  const els = {};
  const seen = { asked: [], saved: [] };
  const ctx = vm.createContext({
    tr,
    fetchAPI: async (method, path, body) => { seen.asked.push([method, path, body.recording]); return answer(body); },
    fileFrom: async (path) => path,
    URL: { createObjectURL: (file) => `blob:${file}`, revokeObjectURL() {} },
    setTimeout() {},
    document: {
      getElementById: (id) => (els[id] ??= { textContent: '' }),
      createElement: () => ({ click() { seen.saved.push([this.href, this.download]); } }),
    },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  return { ctx, els, seen };
}

test('a log is started, then saved', async () => {
  const p = open();
  await p.ctx.reportLog();
  assert.equal(p.els['report-log'].textContent, 'Save the log');
  assert.deepEqual(p.seen.saved, []);
  await p.ctx.reportLog();
  assert.deepEqual(p.seen.asked, [['PUT', '/report', true], ['PUT', '/report', false]]);
  assert.deepEqual(p.seen.saved, [['blob:/report/log', 'rust-connect-log.txt']]);
  assert.equal(p.els['report-log'].textContent, 'Start a log');
});

test('one that cannot be started says why', async () => {
  const p = open(() => { throw new Error('there is no log to record'); });
  await p.ctx.reportLog();
  assert.equal(p.els['report-status'].textContent, 'there is no log to record');
  assert.equal(p.els['report-log'].disabled, false);
});
