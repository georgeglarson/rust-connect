// The last review's fixes, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const markup = page.slice(0, page.indexOf('<script'));
const functions = (...names) => names.map((name) => {
  const start = page.search(new RegExp(`(async )?function ${name}\\(`));
  assert.ok(start >= 0, name);
  return page.slice(start, page.indexOf('\n        }\n', start) + 11);
}).join('\n');

// An element as far as the page uses one; `focus` moves the document's focus.
function node(doc, extra = {}) {
  const classes = new Set();
  const el = {
    style: {}, dataset: {}, children: [], textContent: '', value: '', disabled: false,
    classList: { toggle: (name, on) => { if (on) classes.add(name); else classes.delete(name); }, contains: (name) => classes.has(name) },
    append(...c) { this.children.push(...c); },
    replaceChildren(...c) {
      if (this.children.some((child) => child.contains?.(doc.activeElement))) doc.activeElement = doc.body;
      this.children = c;
    },
    contains(other) { return other === this || this.children.some((child) => child.contains?.(other)); },
    focus() { doc.activeElement = this; },
    closest: () => null,
    ...extra,
  };
  return el;
}
function world(extra = {}) {
  const doc = {};
  doc.body = node(doc);
  doc.activeElement = doc.body;
  const els = {};
  doc.getElementById = (id) => (els[id] ??= node(doc));
  doc.createElement = () => node(doc);
  doc.querySelector = () => null;
  doc.querySelectorAll = () => [];
  const ctx = vm.createContext({
    tr, currentDeviceId: 'd', logEvent() {}, setTimeout, document: doc,
    fetchAPI: async () => { throw new Error('it said no'); },
    ...extra,
  });
  return { doc, els, ctx, node: (more) => node(doc, more), run: (...names) => vm.runInContext(`${sayInSource}\n${functions(...names)}`, ctx) };
}
const red = (el) => el.classList.contains('error');

// ---- 1, 2: commands say how it went on their card, and lock the button

function commandWorld() {
  const w = world();
  const card = w.node();
  const status = w.node();
  card.querySelector = () => status;
  const button = () => w.node({ tagName: 'BUTTON', closest: (s) => (s === '[data-feature]' ? card : null) });
  const puts = [];
  w.ctx.fetchAPI = async (method, path, body) => { if (method === 'PUT') puts.push(body); return { data: {} }; };
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {}, loadCommands: async () => {}, crypto });
  vm.runInContext('let settingsSeq = 0;', w.ctx);
  w.run('statusFor', 'enableField', 'saveSettings', 'saveCommand', 'addCommand');
  return { ...w, status, button, puts };
}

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

// ---- 3: the notification applications keep the focus when they are rebuilt

function appsWorld() {
  const w = world();
  w.run('showNotifyApps', 'saveNotifyApp', 'loadNotifyApps');
  vm.runInContext('let notifyAppsSeq = 0; function enterSaves() {}', w.ctx);
  w.ctx.fetchAPI = async () => ({ data: { apps: [{ name: 'mail', send: true }, { name: 'chat', send: true, except: 'x' }] } });
  const list = w.doc.getElementById('notify-apps');
  return { ...w, list };
}
const rowOf = (list, app) => list.children.find((row) => row.app === app);

test('a rebuild puts the focus back on the pattern that had it', () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  w.doc.activeElement = rowOf(w.list, 'chat').pattern;
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  assert.equal(w.doc.activeElement, rowOf(w.list, 'chat').pattern);
});

test('a rebuild puts the focus back on the box that had it', () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  w.doc.activeElement = rowOf(w.list, 'mail').box;
  w.ctx.showNotifyApps([{ name: 'mail', send: false }, { name: 'chat', send: true }]);
  assert.equal(w.doc.activeElement, rowOf(w.list, 'mail').box);
});

test('focus elsewhere is not taken by a rebuild', () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }]);
  const other = w.node();
  w.doc.activeElement = other;
  w.ctx.showNotifyApps([{ name: 'mail', send: true }]);
  assert.equal(w.doc.activeElement, other);
});

test('a save that dropped the focus to the page gets it back on the same control', async () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  for (const which of ['box', 'pattern']) {
    const control = rowOf(w.list, 'chat')[which];
    w.doc.activeElement = control;
    w.ctx.saveSettings = async () => { w.doc.activeElement = w.doc.body; return true; };
    await w.ctx.saveNotifyApp('chat', {}, which === 'pattern' ? control : undefined, which === 'box' ? control : undefined);
    assert.equal(w.doc.activeElement, rowOf(w.list, 'chat')[which], which);
  }
});

// ---- 4: a failed "Ask the phone again" is seen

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

// ---- 5: a switch keeps its focus

test('a switch used by keyboard has its focus after the save', async () => {
  const w = world();
  const box = w.node({ checked: true });
  w.doc.activeElement = box;
  w.ctx.statusFor = () => w.node();
  w.ctx.fetchAPI = async () => { w.doc.activeElement = w.doc.body; return {}; };
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(w.doc.activeElement, box);
  assert.equal(box.disabled, false);
});

test('a switch that was not in use does not take the focus', async () => {
  const w = world();
  const box = w.node({ checked: true });
  w.ctx.statusFor = () => w.node();
  w.ctx.fetchAPI = async () => ({});
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(w.doc.activeElement, w.doc.body);
});

// ---- 6: a failure is red wherever it is written

test('sayOn marks a failure and the next word clears it', () => {
  const w = world();
  w.run('sayOn');
  const el = w.node();
  w.ctx.sayOn(el, 'no', true);
  assert.ok(red(el));
  w.ctx.sayOn(el, 'Saved');
  assert.ok(!red(el));
  assert.equal(el.textContent, 'Saved');
});

test('a switch that was refused says so in red, and a later Saved clears it', async () => {
  const w = world();
  const status = w.node();
  w.ctx.statusFor = () => status;
  const box = w.node({ checked: true });
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(status.textContent, 'it said no');
  assert.ok(red(status));
  w.ctx.fetchAPI = async () => ({});
  await w.ctx.switchFeature('ping', box);
  assert.equal(status.textContent, 'Saved');
  assert.ok(!red(status));
});

test('a setting that was refused is red, and Saved clears it', async () => {
  const w = commandWorld();
  const field = w.button();
  w.ctx.fetchAPI = async (method) => { if (method === 'PUT') throw new Error('not allowed'); return { data: {} }; };
  await w.ctx.saveSettings({ battery_low: true }, field);
  assert.ok(red(w.status));
  w.ctx.fetchAPI = async () => ({ data: {} });
  await w.ctx.saveSettings({ battery_low: true }, field);
  assert.equal(w.status.textContent, 'Saved');
  assert.ok(!red(w.status));
});

test('the failures of the search, the sound, the folder, the report and the files are red', async () => {
  const w = world();
  w.run('searchAgain', 'tryRingSound', 'chooseFolder', 'reportLog', 'browseFiles', 'unmountFiles');
  const status = w.node();
  w.ctx.statusFor = () => status;
  w.ctx.refreshData = () => {};
  await w.ctx.searchAgain();
  assert.ok(red(w.els['search-status']), 'search');
  await w.ctx.tryRingSound();
  assert.ok(red(status), 'sound');
  status.classList.toggle('error', false);
  w.ctx.document.querySelector = () => w.node();
  await w.ctx.chooseFolder();
  assert.ok(red(status), 'folder');
  await w.ctx.browseFiles();
  assert.ok(red(w.els['sftp-status']), 'browse');
  w.els['sftp-status'].classList.toggle('error', false);
  await w.ctx.unmountFiles();
  assert.ok(red(w.els['sftp-status']), 'unmount');
});

test('every failure writer says failed, and the Files line is a status line', () => {
  const script = page.slice(page.indexOf('<script'));
  assert.doesNotMatch(script, /textContent = tr\(e\.message\)/);
  assert.doesNotMatch(script, /textContent = tr\('Not sent/);
  assert.doesNotMatch(script, /textContent = tr\('That did not arrive/);
  assert.match(markup, /<p id="sftp-status"[^>]*role="status"/);
});

test('resetting the settings clears the failure mark of the card lines', () => {
  const w = world();
  const card = w.node();
  card.classList.toggle('error', true);
  w.doc.querySelectorAll = (s) => (s === '.card-status' ? [card] : []);
  Object.assign(w.ctx, { lockSettings() {}, showFeatures() {}, showSettings() {} });
  vm.runInContext('let settingsSeq = 0, scrollToCommands = false;', w.ctx);
  w.run('resetSettings');
  w.ctx.resetSettings();
  assert.ok(!red(card));
});

// ---- 7 and the minor ones

test('the focus ring shows on the yellow banner', () => {
  assert.match(markup, /\.ringing :focus-visible\s*\{\s*outline-color:\s*var\(--on-accent\)/);
});

test('a feature card wraps instead of overflowing', () => {
  assert.match(markup, /\.feature-head\s*\{[^}]*flex-wrap:\s*wrap/);
  assert.match(markup, /\.feature-title\s*\{[^}]*max-width:\s*100%/);
  assert.doesNotMatch(markup, /\.feature-title\s*\{[^}]*white-space:\s*nowrap/);
});

test('the Files tab no longer reads settings', () => {
  assert.doesNotMatch(page, /refreshData\('sftp'\); loadTransfers\(\); saveSettings\(null\)/);
});

test('a plugin list that cannot be read is said at the top of Settings', async () => {
  const w = world();
  w.run('loadFeatures');
  vm.runInContext('let featuresSeq = 0;', w.ctx);
  await w.ctx.loadFeatures();
  assert.equal(w.els['settings-status'].textContent, 'it said no');
  assert.ok(red(w.els['settings-status']));
});

test('the list of tabs is named by the selected device', () => {
  assert.match(markup, /<div class="tabs" id="plugin-tabs" role="tablist" aria-labelledby="selected-device-name">/);
});

test('arrows with a modifier are left to the browser', () => {
  const w = world();
  const tabs = [w.node({ dataset: { tab: 'a' } }), w.node({ dataset: { tab: 'b' } })];
  w.doc.querySelectorAll = () => tabs;
  w.ctx.switchTab = () => { throw new Error('switched'); };
  w.doc.documentElement = { dir: 'ltr' };
  w.run('moveTab');
  for (const mod of ['altKey', 'ctrlKey', 'metaKey']) {
    w.ctx.moveTab({ key: 'ArrowRight', target: tabs[0], [mod]: true, preventDefault() { throw new Error('prevented'); } });
  }
});

// ---- the re-review: Add stays locked until the list is read again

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

// ---- the race: an error from /plugins is not wiped by the settings read

test('the settings read does not wipe what the plugin list said', async () => {
  const w = world();
  let answer;
  w.ctx.fetchAPI = (method, path) => (path.endsWith('/plugins') ? Promise.reject(new Error('plugins down')) : new Promise((r) => { answer = r; }));
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {} });
  vm.runInContext('let settingsSeq = 0, featuresSeq = 0;', w.ctx);
  w.run('statusFor', 'enableField', 'saveSettings', 'loadFeatures');
  const features = w.ctx.loadFeatures();
  const read = w.ctx.saveSettings(null);
  await features;
  assert.equal(w.els['settings-status'].textContent, 'plugins down');
  answer({ data: {} });
  await read;
  assert.equal(w.els['settings-status'].textContent, 'plugins down');
  assert.ok(red(w.els['settings-status']));
});

test('entering Settings clears the line once, before the reads', () => {
  assert.match(page, /if \(tabId === 'settings'\) \{ sayIn\('settings-status', ''\); loadFeatures\(\); saveSettings\(null\);/);
});

// ---- a command row's Save keeps the keyboard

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

// ---- a browse that opened nothing is a failure

test('no file manager is said in red', async () => {
  const w = world();
  w.ctx.fetchAPI = async () => ({ data: { opened: false } });
  w.ctx.refreshData = () => {};
  w.run('browseFiles');
  await w.ctx.browseFiles();
  assert.equal(w.els['sftp-status'].textContent, 'No file manager could be started on this computer.');
  assert.ok(red(w.els['sftp-status']));
});
