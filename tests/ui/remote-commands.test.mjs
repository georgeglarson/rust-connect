// The commands another device offers, run against the functions in the
// shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, commandWorld, markup, red, appsWorld, rowOf, timedOut } from './world.mjs';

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
  assert.match(markup, /<button id="add-command" onclick="addCommand\(this\)">Add<\/button>/);
  const script = page.slice(page.indexOf('<script'));
  assert.match(script, /button\(tr\('Save'\), \(b\) => change\(\{[^}]*\}, row\.fields, b\)\)/);
  assert.match(script, /button\(tr\('Remove'\), \(b\) => change\(null, \[\], b\), 'danger'\)/);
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
  vm.runInContext('let readyMade = [];', w.ctx);
  const data = { commands: [{ key: 'a', name: 'n', command: 'c' }, { key: 'b', name: 'm', command: 'd' }], ready_made: [] };
  w.ctx.fetchAPI = async () => ({ data });
  w.ctx.showCommands(data);
  const list = w.els['offered-commands'];
  const save = (key) => list.children.find((row) => row.key === key).children[2];
  w.doc.activeElement = save('b');
  await w.ctx.loadCommands({ key: 'b', token: 0 });
  assert.equal(w.doc.activeElement, save('b'));
  assert.notEqual(save('b'), undefined);
});

test('a rebuild does not take focus that is elsewhere', async () => {
  const w = world();
  w.els['ready-made-commands'] = w.node();
  w.run('showCommands', 'loadCommands');
  vm.runInContext('let readyMade = [];', w.ctx);
  const data = { commands: [{ key: 'a', name: 'n', command: 'c' }], ready_made: [] };
  w.ctx.fetchAPI = async () => ({ data });
  w.ctx.showCommands(data);
  const other = w.node();
  w.doc.activeElement = other;
  await w.ctx.loadCommands({ key: 'a', token: 0 });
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
  const add = w.button();
  w.doc.activeElement = add;
  await w.ctx.saveCommand('k', { name: 'a', command: 'b' }, [], add);
  assert.deepEqual(JSON.parse(JSON.stringify(kept)), [{ key: 'k', token: 1 }, { removed: 'k', token: 2 }, null]);
});

// ---- the review panel's fix wave: command rows

test('a row being saved has its fields locked with its button, until the list is read', async () => {
  const w = commandWorld();
  const nameField = w.node({ value: 'a' });
  const commandField = w.node({ value: 'b' });
  const save = w.button();
  let release;
  const reading = new Promise((r) => { release = r; });
  let reads = 0;
  w.ctx.loadCommands = () => { reads++; return reading; };
  const saving = w.ctx.saveCommand('k', { name: 'a', command: 'b' }, [nameField, commandField], save);
  assert.equal(nameField.disabled, true, 'while it is sent');
  assert.equal(commandField.disabled, true);
  while (!reads) await new Promise((r) => setImmediate(r));
  assert.equal(nameField.disabled, true, 'while the list is read');
  assert.equal(commandField.disabled, true);
  assert.equal(save.disabled, true, 'no second save while the list is read');
  release(true);
  await saving;
  assert.equal(nameField.disabled, false);
  assert.equal(commandField.disabled, false);
});

test('a refused row save frees its fields', async () => {
  const w = commandWorld();
  const field = w.node({ value: 'a' });
  w.ctx.fetchAPI = async (method) => { if (method === 'PUT') throw new Error('no'); return { data: {} }; };
  await w.ctx.saveCommand('k', { name: 'a', command: 'b' }, [field], w.button());
  assert.equal(field.disabled, false);
});

test('a saved command stays saved when the list cannot be read after: Add clears, the card line is red', async () => {
  const w = listWorld();
  const puts = [];
  const add = w.node({ tagName: 'BUTTON', closest: () => null });
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  w.ctx.fetchAPI = async (method, path, body) => {
    if (method === 'PUT') { puts.push(body); return { data: {} }; }
    throw new Error('list down');
  };
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {}, crypto });
  w.run('enableField', 'markRefused', 'accepted', 'putBack', 'saveSettings', 'saveCommand', 'addCommand');
  await w.ctx.addCommand(add);
  assert.equal(puts.length, 1);
  assert.equal(w.els['new-command-name'].value, '');
  assert.equal(w.els['new-command'].value, '');
  assert.equal(w.status.textContent, 'list down');
  assert.ok(red(w.status));
});

function listWorld() {
  const w = world();
  const card = w.node();
  const status = w.node();
  card.querySelector = () => status;
  w.els['ready-made-commands'] = w.node();
  w.els['offered-commands'] = w.node({ closest: () => card });
  w.els['notify-apps'] = w.node({ closest: () => card });
  vm.runInContext('let readyMade = [];', w.ctx);
  w.run('statusFor', 'showCommands', 'loadCommands', 'showNotifyApps', 'loadNotifyApps');
  return { ...w, status };
}

test('a commands list that cannot be read says so in red on its card', async () => {
  const w = listWorld();
  await w.ctx.loadCommands();
  assert.equal(w.status.textContent, 'it said no');
  assert.ok(red(w.status));
});

test('a commands list that is read writes nothing on the card line', async () => {
  const w = listWorld();
  w.ctx.fetchAPI = async () => ({ data: { commands: [], ready_made: [] } });
  await w.ctx.loadCommands();
  assert.equal(w.status.textContent, '');
  assert.ok(!red(w.status));
});

test('notification apps that cannot be read say so in red on their card', async () => {
  const w = listWorld();
  await w.ctx.loadNotifyApps();
  assert.equal(w.status.textContent, 'it said no');
  assert.ok(red(w.status));
});

function rowsWorld(keys) {
  const w = listWorld();
  const data = { commands: keys.map((key) => ({ key, name: `n${key}`, command: `c${key}` })), ready_made: [] };
  w.ctx.showCommands(data);
  const list = w.els['offered-commands'];
  const row = (key) => list.children.find((r) => r.key === key);
  const add = w.node();
  w.els['add-command'] = add;
  return { ...w, data, list, row, add };
}

test('after a Remove the focus goes to the next row Remove button', () => {
  const w = rowsWorld(['a', 'b', 'c']);
  w.doc.activeElement = w.row('b').removeButton;
  w.ctx.showCommands({ ...w.data, commands: w.data.commands.filter((c) => c.key !== 'b') }, { removed: 'b', token: 0 });
  assert.ok(w.row('c').removeButton);
  assert.equal(w.doc.activeElement, w.row('c').removeButton);
});

test('after a Remove of the last row the focus goes to Add', () => {
  const w = rowsWorld(['a', 'b']);
  w.doc.activeElement = w.row('b').removeButton;
  w.ctx.showCommands({ ...w.data, commands: w.data.commands.filter((c) => c.key !== 'b') }, { removed: 'b', token: 0 });
  assert.equal(w.doc.activeElement, w.add);
});

test('after a Remove the focus is not taken from where it went', () => {
  const w = rowsWorld(['a', 'b']);
  const other = w.node();
  w.doc.activeElement = other;
  w.ctx.showCommands({ ...w.data, commands: w.data.commands.filter((c) => c.key !== 'b') }, { removed: 'b', token: 0 });
  assert.equal(w.doc.activeElement, other);
});

test('a row Save gets the focus back only when it was on the page or on that Save', () => {
  const w = rowsWorld(['a', 'b']);
  w.doc.activeElement = w.row('a').fields[0];
  w.ctx.showCommands(w.data, { key: 'b', token: 0 });
  assert.equal(w.doc.activeElement, w.row('a').fields[0], 'a field being typed in keeps the focus, rebuilt');
  const w2 = rowsWorld(['a', 'b']);
  w2.doc.activeElement = w2.row('b').save;
  w2.ctx.showCommands(w2.data, { key: 'b', token: 0 });
  assert.equal(w2.doc.activeElement, w2.row('b').save);
  const w3 = rowsWorld(['a', 'b']);
  w3.doc.activeElement = w3.doc.body;
  w3.ctx.showCommands(w3.data, { key: 'b', token: 0 });
  assert.equal(w3.doc.activeElement, w3.row('b').save);
});

test('the buttons of a row name the command', () => {
  const w = rowsWorld(['a']);
  assert.equal(w.row('a').save.ariaLabel, 'Save na');
  assert.equal(w.row('a').removeButton.ariaLabel, 'Remove na');
});

test('after a Remove the focus skips the shared commands, which have no Remove', () => {
  for (const [keys, to] of [[['a', 's', 'c'], 'c'], [['a', 's'], 'add']]) {
    const w = listWorld();
    const add = w.node();
    w.els['add-command'] = add;
    const commands = keys.map((key) => ({ key, name: `n${key}`, command: `c${key}`, shared: key === 's' }));
    w.ctx.showCommands({ commands, ready_made: [] });
    const row = (key) => w.els['offered-commands'].children.find((r) => r.key === key);
    w.doc.activeElement = row('a').removeButton;
    w.ctx.showCommands({ commands: commands.filter((c) => c.key !== 'a'), ready_made: [] }, { removed: 'a', token: 0 });
    assert.equal(w.doc.activeElement, to === 'add' ? add : row(to).removeButton, keys.join());
  }
});

test('a field being typed in keeps the focus and its caret through a rebuild of the list', () => {
  const w = rowsWorld(['a', 'b']);
  const field = w.row('b').fields[1];
  field.value = 'cb and more';
  Object.assign(field, { selectionStart: 3, selectionEnd: 6 });
  field.focus();
  w.ctx.showCommands(w.data, { key: 'a', token: 0 });
  const rebuilt = w.row('b').fields[1];
  assert.notEqual(rebuilt, field);
  assert.equal(w.doc.activeElement, rebuilt);
  assert.deepEqual([rebuilt.value, rebuilt.selectionStart, rebuilt.selectionEnd], ['cb and more', 3, 6]);
});

// ---- round 2 after #185: a reload gives the focus back only for the latest save

test('a command list reloaded after a save gives no focus back once a newer save has started', async () => {
  const w = rowsWorld(['a', 'b']);
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {} });
  w.run('enableField', 'markRefused', 'accepted', 'putBack', 'saveSettings', 'saveCommand');
  w.ctx.fetchAPI = async (method) => {
    if (method === 'PUT') {
      // Another save is started meanwhile, and the page has the focus.
      vm.runInContext('focusTurn++', w.ctx);
      w.doc.activeElement = w.doc.body;
      return { data: {} };
    }
    return { data: w.data };
  };
  const save = w.row('b').save;
  save.focus();
  await save.onclick();
  assert.notEqual(w.doc.activeElement, w.row('b').save);
  assert.equal(w.doc.activeElement, w.doc.body);
});

test('an application list reloaded after a save gives no focus back once a newer save has started', async () => {
  const w = appsWorld();
  await w.ctx.loadNotifyApps();
  const box = rowOf(w.list, 'mail').box;
  box.focus();
  w.ctx.saveSettings = async () => {
    vm.runInContext('focusTurn++', w.ctx);
    w.doc.activeElement = w.doc.body;
    return true;
  };
  await w.ctx.saveNotifyApp('mail', { send: false }, undefined, box);
  assert.equal(w.doc.activeElement, w.doc.body);
});

// ---- An Add pressed again after it failed

// Presses Add for each of [name, command, what the request does, device],
// and gives the key each was sent with.
async function adds(...presses) {
  const w = commandWorld();
  const add = w.button();
  const keys = [];
  for (const [name, command, fails, device = 'd'] of presses) {
    w.ctx.currentDeviceId = device;
    w.els['new-command-name'] = w.node({ value: name });
    w.els['new-command'] = w.node({ value: command });
    w.ctx.fetchAPI = async (method, path, body) => {
      if (method !== 'PUT') return { data: {} };
      keys.push(Object.keys(body.commands)[0]);
      if (fails) throw timedOut();
      return { data: {} };
    };
    await w.ctx.addCommand(add);
  }
  assert.equal(keys.length, presses.length);
  return keys;
}

test('an Add that failed, pressed again as it is, is sent under the same key', async () => {
  // The daemon may have stored the first: the second then takes its place.
  const [first, again, third] = await adds(['Lights', 'off', true], [' Lights ', 'off', true], ['Lights', 'off', false]);
  assert.equal(again, first);
  assert.equal(third, first);
});

test('an Add that differs from the one that failed is a command of its own', async () => {
  for (const [what, ...other] of [
    ['command', 'Lights', 'on', false],
    ['command with a space', 'Lights', 'off ', false],
    ['name', 'Lamp', 'off', false],
    ['device', 'Lights', 'off', false, 'e'],
  ]) {
    const [first, second] = await adds(['Lights', 'off', true], other);
    assert.notEqual(second, first, what);
  }
});

test('an Add that worked is forgotten: the same one again is a second command', async () => {
  const [first, again, second] = await adds(['Lights', 'off', true], ['Lights', 'off', false], ['Lights', 'off', false]);
  assert.equal(again, first);
  assert.notEqual(second, first);
});

test('an Add that failed keeps its key while others are added, here or on another device', async () => {
  const [first, , again] = await adds(['Lights', 'off', true], ['Lamp', 'on', false], ['Lights', 'off', false]);
  assert.equal(again, first);
  const [here, , back] = await adds(['Lights', 'off', true], ['Lights', 'off', false, 'e'], ['Lights', 'off', false]);
  assert.equal(back, here);
});

// An Add that timed out but was kept, its command in the list, and the Add
// form as it was. `press` gives the key of the next request and its answer.
async function keptAdd() {
  const w = listWorld();
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {}, crypto });
  w.run('enableField', 'markRefused', 'accepted', 'putBack', 'saveSettings', 'saveCommand', 'addCommand');
  const puts = [];
  w.ctx.fetchAPI = (method, path, body) => (method === 'PUT'
    ? new Promise((ok, no) => puts.push({ key: Object.keys(body.commands)[0], ok: () => ok({ data: {} }), no: () => no(timedOut()) }))
    : Promise.reject(new Error('not read')));
  const next = async () => { while (!puts.length) await new Promise((r) => setImmediate(r)); return puts.shift(); };
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  const add = w.node({ tagName: 'BUTTON' });
  const press = () => w.ctx.addCommand(add);
  const adding = press();
  const { key, no } = await next();
  no();
  await adding;
  w.ctx.showCommands({ commands: [{ key, name: 'Lights', command: 'off' }, { key: 'other', name: 'Lamp', command: 'on' }], ready_made: [] });
  const [row, other] = w.els['offered-commands'].children;
  return { row, other, key, press, next };
}

test('an Add that was kept, then changed or removed in the list, is not written over', async () => {
  for (const which of ['save', 'removeButton']) {
    const { row, key, press, next } = await keptAdd();
    const changing = row[which].onclick();
    const put = await next();
    assert.equal(put.key, key);
    put.ok();
    await changing;
    const adding = press();
    const again = await next();
    assert.notEqual(again.key, key, which);
    again.ok();
    await adding;
  }
});

test('an Add tried again while its command is changed in the list does not take that key back when it fails', async () => {
  const { row, key, press, next } = await keptAdd();
  const retry = press();
  const sent = await next();
  assert.equal(sent.key, key);
  const changing = row.save.onclick();
  sent.no();
  // The change was queued before the read after the failure.
  (await next()).ok();
  await Promise.all([retry, changing]);
  const adding = press();
  const again = await next();
  assert.notEqual(again.key, key);
  again.ok();
  await adding;
});

test('an Add that failed keeps its key when another command is changed in the list', async () => {
  const { other, key, press, next } = await keptAdd();
  const changing = other.save.onclick();
  (await next()).ok();
  await changing;
  const adding = press();
  const again = await next();
  assert.equal(again.key, key);
  again.ok();
  await adding;
});
