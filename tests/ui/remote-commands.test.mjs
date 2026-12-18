// The commands another device offers, run against the functions in the
// shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, commandWorld, markup, red } from './world.mjs';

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

test('a command saved or refused says so on its own card', async () => {
  const w = commandWorld();
  const add = w.button();
  await w.ctx.saveCommand('k', { name: 'a', command: 'b' }, [], add);
  assert.equal(w.status.textContent, 'Saved');
  assert.equal(w.els['settings-status'], undefined, 'not at the top of Settings');
  w.ctx.fetchAPI = async (method) => { if (method === 'PUT') throw new Error('not allowed'); return { data: {} }; };
  await w.ctx.saveCommand('k', null, [], add);
  assert.equal(w.status.textContent, 'not allowed');
  assert.ok(red(w.status));
});

test('two quick clicks on Add make one command', async () => {
  const w = commandWorld();
  const add = w.button();
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  const click = () => { if (!add.disabled) return w.ctx.addCommand(add); };
  await Promise.all([click(), click()]);
  assert.equal(w.puts.length, 1);
  assert.equal(add.disabled, false, 'free again afterwards');
});

test('a button used by keyboard gets its focus back after the save', async () => {
  const w = commandWorld();
  const add = w.button();
  w.doc.activeElement = add;
  const saving = w.ctx.saveCommand('k', { name: 'a', command: 'b' }, [], add);
  w.doc.activeElement = w.doc.body; // a disabled button drops the focus
  await saving;
  assert.equal(w.doc.activeElement, add);
});

test('the buttons of a command row and Add pass themselves', () => {
  assert.match(markup, /<button onclick="addCommand\(this\)">Add<\/button>/);
  const script = page.slice(page.indexOf('<script'));
  assert.match(script, /button\(tr\('Save'\), \(b\) => save\(b\)\)/);
  assert.match(script, /button\(tr\('Remove'\), \(b\) => saveCommand\(key, null, \[\], b\), 'danger'\)/);
});

test('a click while the list is read again after an Add makes no second command', async () => {
  const w = commandWorld();
  const add = w.button();
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  let release;
  const reading = new Promise((resolve) => { release = resolve; });
  w.ctx.loadCommands = () => reading;
  const click = () => { if (!add.disabled) return w.ctx.addCommand(add); };
  const first = click();
  while (w.puts.length < 1 || !add.disabled) await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  assert.ok(add.disabled, 'still locked while the list is read');
  click();
  release();
  await first;
  assert.equal(w.puts.length, 1);
  assert.equal(add.disabled, false);
});

test('Add keeps its focus through the whole save', async () => {
  const w = commandWorld();
  const add = w.button();
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  w.doc.activeElement = add;
  w.ctx.loadCommands = async () => { w.doc.activeElement = w.doc.body; };
  await w.ctx.addCommand(add);
  assert.equal(w.doc.activeElement, add);
});

test('a saved row gets its Save button back when the rebuild dropped the focus', async () => {
  const w = world();
  w.els['ready-made-commands'] = w.node();
  w.run('showCommands', 'loadCommands');
  vm.runInContext('let readyMade = [], commandsSeq = 0;', w.ctx);
  const data = { commands: [{ key: 'a', name: 'n', command: 'c' }, { key: 'b', name: 'm', command: 'd' }], ready_made: [] };
  w.ctx.fetchAPI = async () => ({ data });
  w.ctx.showCommands(data);
  const list = w.els['offered-commands'];
  const save = (key) => list.children.find((row) => row.key === key).children[2];
  w.doc.activeElement = save('b');
  await w.ctx.loadCommands({ key: 'b' });
  assert.equal(w.doc.activeElement, save('b'));
  assert.notEqual(save('b'), undefined);
});

test('a rebuild does not take focus that is elsewhere', async () => {
  const w = world();
  w.els['ready-made-commands'] = w.node();
  w.run('showCommands', 'loadCommands');
  vm.runInContext('let readyMade = [], commandsSeq = 0;', w.ctx);
  const data = { commands: [{ key: 'a', name: 'n', command: 'c' }], ready_made: [] };
  w.ctx.fetchAPI = async () => ({ data });
  w.ctx.showCommands(data);
  const other = w.node();
  w.doc.activeElement = other;
  await w.ctx.loadCommands({ key: 'a' });
  assert.equal(w.doc.activeElement, other);
});

test('saveCommand asks for the focus back only for a row Save that had it', async () => {
  const w = commandWorld();
  const kept = [];
  w.ctx.loadCommands = async (keep) => { kept.push(keep); };
  const save = w.button();
  w.doc.activeElement = save;
  await w.ctx.saveCommand('k', { name: 'a', command: 'b' }, [{}], save);
  const remove = w.button();
  w.doc.activeElement = remove;
  await w.ctx.saveCommand('k', null, [], remove);
  assert.deepEqual(JSON.parse(JSON.stringify(kept)), [{ key: 'k' }, null]);
});
