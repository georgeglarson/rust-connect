// The commands another device offers, run against the functions in the
// shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf("// --- The device's commands ---");
const section = page.slice(start, page.indexOf('// --- SSE & Event Log ---', start));

function open({ state = 'connected', answer }) {
  const els = {};
  const element = () => {
    const el = { style: {}, children: [], textContent: '' };
    el.append = (...c) => el.children.push(...c);
    el.replaceChildren = (...c) => { el.children = c; el.textContent = ''; };
    return el;
  };
  const seen = { asked: [] };
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'd', knownDevices: [{ id: 'd', state }], logEvent() {},
    fetchAPI: async (method, path) => { seen.asked.push(`${method} ${path}`); return { data: await answer(method) }; },
    document: { createElement: element, getElementById: (id) => (els[id] ??= element()) },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  return { ctx, seen, list: () => els['remote-commands'], edit: () => els['edit-remote-commands'], says: () => els['remote-commands-status'] };
}

const some = { commands: { 'b/1': { name: 'Sleep', command: 'zzz' }, a: { name: 'Lights', command: 'off' } }, can_add_command: true };

test('its commands are listed by name and run by key', async () => {
  const p = open({ answer: () => some });
  await p.ctx.loadRemoteCommands();
  const rows = p.list().children;
  assert.deepEqual(rows.map((r) => r.children.map((c) => c.textContent)), [['Lights', 'off'], ['Sleep', 'zzz']]);
  await rows[1].children[0].onclick();
  await p.ctx.editRemoteCommands();
  assert.deepEqual(p.seen.asked.slice(1), ['POST /devices/d/remotecommands/b%2F1/trigger', 'POST /devices/d/remotecommands/edit']);
  assert.ok(!rows[0].children[0].disabled && !p.edit().disabled && p.edit().style.display === '');
});

test('one that is away shows them and runs none', async () => {
  const p = open({ state: 'disconnected', answer: () => some });
  await p.ctx.loadRemoteCommands();
  assert.ok(p.list().children.every((r) => r.children[0].disabled) && p.edit().disabled);
});

test('a device without commands, and one that refuses', async () => {
  const p = open({ answer: (method) => { if (method === 'POST') throw new Error('no'); return { commands: {}, can_add_command: false }; } });
  await p.ctx.loadRemoteCommands();
  assert.match(p.list().textContent, /none/);
  assert.equal(p.edit().style.display, 'none');
  await p.ctx.editRemoteCommands();
  assert.equal(p.says().textContent, 'no');
});

test('an answer about a device that is not shown any more changes nothing', async () => {
  const p = open({ answer: () => { p.ctx.currentDeviceId = 'e'; return some; } });
  await p.ctx.loadRemoteCommands();
  assert.equal(p.list(), undefined);
});
