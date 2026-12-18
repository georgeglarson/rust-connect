// Naming, hiding and announcing this computer, run against the functions in
// the shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world } from './world.mjs';

const tick = () => new Promise((r) => setImmediate(r));

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- This computer ---');
const section = page.slice(start, page.indexOf('// --- Pairing ---', start));

const desk = { name: 'desk', visible: true, lan: true, bluetooth: true, tray: true, browser: false, addresses: ['100.64.0.7'], alerts: {}, shortcuts: { state: 'off', keys: [] } };

function open(answer) {
  const els = {};
  const node = () => ({
    style: {}, children: [], value: '', textContent: '', open: true,
    append(...c) { this.children.push(...c); },
    replaceChildren(...c) { this.children = c; },
  });
  const el = (id) => (els[id] ??= node());
  const asked = [];
  const later = [];
  const ctx = vm.createContext({
    tr,
    fetchAPI: async (method, path, body) => {
      // From the page's realm: compared as plain data.
      asked.push(JSON.parse(JSON.stringify([method, path, body ?? null])));
      return { data: await answer(method, body) };
    },
    document: { getElementById: el, createElement: node },
    setTimeout: (what) => later.push(what),
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  return { ctx, el, asked, later };
}

test('what is set for this computer is shown, and can then be changed', async () => {
  const p = open(() => desk);
  assert.ok(await p.ctx.saveComputer());
  assert.equal(p.el('computer-name').value, 'desk');
  assert.ok(p.el('computer-visible').checked);
  assert.equal(p.el('computer-form').disabled, false);
  const [row] = p.el('computer-addresses').children;
  assert.equal(row.children[0].textContent, '100.64.0.7');
  await row.children[1].onclick();
  assert.deepEqual(p.asked, [['GET', '/computer', null], ['PUT', '/computer', { addresses: [] }]]);
});

test('closing the section asks nothing', async () => {
  const p = open(() => desk);
  p.el('computer').open = false;
  await p.ctx.saveComputer();
  assert.deepEqual(p.asked, []);
});

test('an address is added to those there are', async () => {
  const p = open((_, body) => ({ ...desk, ...body }));
  await p.ctx.saveComputer();
  p.el('new-address').value = ' box.example ';
  await p.ctx.addAddress();
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { addresses: ['100.64.0.7', 'box.example'] }]);
  assert.equal(p.el('new-address').value, '');
});

test('a refused change says why; what was typed stays and a box goes back', async () => {
  const p = open((method) => { if (method === 'PUT') throw new Error('not a name'); return desk; });
  await p.ctx.saveComputer();
  p.el('new-address').value = 'a b';
  await p.ctx.addAddress();
  assert.equal(p.el('new-address').value, 'a b');
  assert.equal(p.el('computer-status').textContent, 'not a name');
  assert.equal(p.el('computer-form').disabled, false);
  p.el('computer-visible').checked = false;
  await p.ctx.saveComputer({ visible: false });
  assert.ok(p.el('computer-visible').checked);
  p.el('computer-tray').checked = false;
  await p.ctx.saveComputer({ tray: false });
  assert.ok(p.el('computer-tray').checked);
});

test('an answer that comes late does not replace a newer one', async () => {
  const waiting = [];
  const p = open(() => new Promise((done) => waiting.push(done)));
  const first = p.ctx.saveComputer();
  const second = p.ctx.saveComputer({ name: 'new' });
  waiting[1]({ ...desk, name: 'new' });
  await second;
  waiting[0](desk);
  await first;
  assert.equal(p.el('computer-name').value, 'new');
});

test('saving the name locks only the name, and says how it went beside the rest', async () => {
  let during;
  const p = open(() => { during = [p.el('computer-form').disabled, field.disabled]; return { ...desk, name: 'new' }; });
  const field = p.el('computer-name');
  p.el('computer-form').disabled = false;
  assert.equal(await p.ctx.saveComputer({ name: 'new' }, field), true);
  assert.deepEqual(during, [false, true]);
  assert.equal(field.disabled, false);
  assert.equal(p.el('computer-status').textContent, 'Saved');
  const refused = open(() => { throw new Error('too long'); });
  const f = refused.el('computer-name');
  assert.equal(await refused.ctx.saveComputer({ name: 'x' }, f), false);
  assert.equal(f.disabled, false);
  assert.equal(refused.el('computer-status').textContent, 'too long');
});

test('saving a box locks only that box, and a refusal is said even when overtaken', async () => {
  const waiting = [];
  const p = open(() => new Promise((done, fail) => waiting.push({ done, fail })));
  const form = p.el('computer-form');
  form.disabled = false;
  const tray = p.el('computer-tray');
  const name = p.el('computer-name');
  const first = p.ctx.saveComputer({ name: 'x'.repeat(40) }, name);
  const second = p.ctx.saveComputer({ tray: false }, tray);
  assert.deepEqual([form.disabled, name.disabled, tray.disabled], [false, true, true]);
  waiting[1].done({ ...desk, tray: false });
  await second;
  waiting[0].fail(new Error('too long'));
  await first;
  assert.deepEqual([name.disabled, tray.disabled], [false, false]);
  assert.equal(p.el('computer-status').textContent, 'too long');
});

test('only a name saved with Enter gets the keyboard back', async () => {
  const p = open(() => ({ ...desk, name: 'new' }));
  const name = p.el('computer-name');
  const focused = [];
  name.focus = (o) => focused.push(o);
  await p.ctx.saveComputer({ name: 'new' }, name);
  assert.equal(focused.length, 0);
  name.enterSave = true;
  await p.ctx.saveComputer({ name: 'new' }, name);
  assert.equal(focused.length, 1);
  assert.equal(focused[0].preventScroll, true);
});

test('a box used by keyboard keeps the focus through its save, a name saved without Enter does not', async () => {
  const p = open(() => ({ ...desk, tray: false }));
  const body = {};
  p.ctx.document.body = body;
  const focused = [];
  const tray = p.el('computer-tray');
  tray.type = 'checkbox';
  tray.focus = (o) => focused.push(o.preventScroll);
  const name = p.el('computer-name');
  name.type = 'text';
  name.focus = () => focused.push('name');
  const run = async (field, change, active) => {
    p.ctx.document.activeElement = active;
    const done = p.ctx.saveComputer(change, field);
    p.ctx.document.activeElement = body;
    await done;
  };
  await run(tray, { tray: false }, name);
  assert.deepEqual(focused, [], 'focus was elsewhere');
  await run(tray, { tray: false }, tray);
  assert.deepEqual(focused, [true]);
  await run(name, { name: 'new' }, name);
  assert.deepEqual(focused, [true]);
});

test('what no browser takes goes back to off', async () => {
  let found = false;
  let on = false;
  const p = open((method, body) => {
    if (method === 'PUT' && !found) throw new Error('no browser of yours was found');
    if (method === 'PUT') on = body.browser;
    return { ...desk, browser: on };
  });
  p.el('computer-browser').checked = true;
  await p.ctx.saveComputer({ browser: true });
  assert.equal(p.el('computer-browser').checked, false);
  assert.match(p.el('computer-status').textContent, /no browser/);
  found = true;
  await p.ctx.saveComputer({ browser: true });
  assert.ok(p.el('computer-browser').checked);
  await p.ctx.saveComputer({ browser: false });
  assert.equal(p.el('computer-browser').checked, false);
});

test('each way to connect has its box, and says when it cannot work', async () => {
  let now = { ...desk, lan: true, bluetooth: false };
  const p = open((method, body) => (now = { ...now, ...body }));
  await p.ctx.saveComputer();
  assert.ok(p.el('computer-lan').checked);
  assert.equal(p.el('computer-bluetooth').checked, false);
  assert.equal(p.el('computer-bluetooth-problem').textContent, '');
  await p.ctx.saveComputer({ bluetooth: true });
  // Found out a moment after it was turned on.
  now.bluetooth_problem = 'Bluetooth is not running on this computer.';
  await p.later.at(-1)();
  assert.ok(p.el('computer-bluetooth').checked);
  assert.equal(p.el('computer-bluetooth-problem').textContent, now.bluetooth_problem);
  // As is that it was turned off.
  const before = p.later.length;
  await p.ctx.saveComputer({ bluetooth: false });
  assert.equal(p.later.length, before + 1);
  assert.notEqual(p.el('computer-bluetooth-problem').textContent, '');
  now.bluetooth_problem = null;
  await p.later.at(-1)();
  assert.equal(p.el('computer-bluetooth-problem').textContent, '');
});

test('a way that could not be turned off stays on', async () => {
  const p = open((method) => { if (method === 'PUT') throw new Error('disk full'); return desk; });
  await p.ctx.saveComputer();
  for (const way of ['lan', 'bluetooth']) {
    p.el(`computer-${way}`).checked = false;
    await p.ctx.saveComputer({ [way]: false });
    assert.ok(p.el(`computer-${way}`).checked, way);
  }
});

test('shortcuts show their keys once the desktop has them', async () => {
  let shortcuts = { state: 'asked', keys: [] };
  const p = open(() => ({ ...desk, shortcuts }));
  await p.ctx.saveComputer({ shortcuts: true });
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { shortcuts: true }]);
  assert.ok(p.el('computer-shortcuts').checked);
  shortcuts = { state: 'on', keys: [{ does: 'Ring S21', keys: 'Meta+R' }] };
  p.el('computer-name').value = 'being typed';
  await p.ctx.askComputer();
  const lines = p.el('computer-shortcut-keys').children.map((line) => line.textContent);
  assert.equal(lines[1], 'Meta+R: Ring S21');
  assert.equal(p.el('computer-name').value, 'being typed');
  shortcuts = { state: 'refused', keys: [] };
  await p.ctx.askComputer();
  assert.equal(p.el('computer-shortcuts').checked, false);
  p.el('computer').open = false;
  await p.ctx.askComputer();
  assert.equal(p.asked.length, 3);
});

test('each kind of event has its popup and its sound', async () => {
  let refuse = false;
  const ping = { popup: true, sound: false, sound_file: '/my/own.wav' };
  const p = open((method, body) => {
    if (refuse) throw new Error('no such file');
    return { ...desk, alerts: { ping: { ...ping, ...body?.alerts.ping } } };
  });
  await p.ctx.saveComputer();
  const row = () => p.el('computer-alerts').children[0].children;
  const [title, popup, , sound, , file] = row();
  assert.equal(title.textContent, 'Ping');
  assert.deepEqual([popup.checked, sound.checked, file], [true, false, undefined]);
  sound.checked = true;
  await sound.onchange();
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { alerts: { ping: { ...ping, sound: true } } }]);
  const set = row()[5];
  assert.equal(set.value, '/my/own.wav');
  set.value = ' ~/bell.ogg ';
  await set.onchange();
  assert.deepEqual(p.asked.at(-1)[2].alerts.ping, { popup: true, sound: true, sound_file: '~/bell.ogg' });
  refuse = true;
  const box = row()[1];
  box.checked = false;
  await box.onchange();
  assert.ok(box.checked);
});

test('the page has words for every kind of event', () => {
  const rust = readFileSync(new URL('../../src/config/alerts.rs', import.meta.url), 'utf8');
  const kinds = rust.slice(rust.indexOf('pub enum Occasion {')).split('}')[0].match(/^    [A-Z]\w+(?=,)/gm);
  assert.equal(kinds.length, 10);
  for (const kind of kinds) {
    const name = kind.trim().replace(/(?<=[a-z])[A-Z]/g, (c) => `_${c}`).toLowerCase();
    assert.ok(section.includes(`            ${name}: tr('`), name);
  }
});

test('searching says who was told', async () => {
  const p = open(() => desk);
  await p.ctx.searchAgain();
  assert.deepEqual(p.asked, [['POST', '/search', null]]);
  assert.match(p.el('search-status').textContent, /appear within seconds/);
  const hidden = open(() => ({ ...desk, visible: false }));
  await hidden.ctx.searchAgain();
  assert.match(hidden.el('search-status').textContent, /hidden/);
  const off = open(() => ({ ...desk, lan: false }));
  await off.ctx.searchAgain();
  assert.match(off.el('search-status').textContent, /turned off/);
});

test('who looks for this computer is shown, and Stop ends it', async () => {
  let answer = { ...desk, ringing_for: 'a' };
  const p = open(() => (typeof answer === 'function' ? answer() : answer));
  p.ctx.knownDevices = [{ id: 'a', name: 'S21' }];
  await p.ctx.askRinging();
  assert.equal(p.el('ringing').style.display, '');
  assert.match(p.el('ringing-for').textContent, /^S21 /);
  await p.ctx.found();
  assert.deepEqual(p.asked.at(-1), ['POST', '/computer/found', null]);
  assert.equal(p.el('ringing').style.display, 'none');
  // It rings again before Stop is answered.
  answer = () => { p.ctx.showRinging('a'); return {}; };
  await p.ctx.found();
  assert.equal(p.el('ringing').style.display, '');
  answer = { ...desk, ringing_for: 'a' };
  // An answer from before it stopped does not bring it back.
  const late = p.ctx.askRinging();
  p.ctx.showRinging(null);
  await late;
  assert.equal(p.el('ringing').style.display, 'none');
});

// ---- the review panel's fix wave: the alert rows keep the keyboard

function alertsWorld(alert) {
  const w = world();
  const computer = { name: 'n', visible: true, tray: true, browser: true, shortcuts: {}, addresses: [], alerts: { ping: alert } };
  Object.assign(w.ctx, { computerAddresses: [], showShortcuts() {}, showWays() {}, EVENTS: { ping: 'Ping' }, askComputer: async () => {} });
  w.els.computer = w.node({ open: true });
  w.els['computer-form'] = w.node();
  w.ctx.fetchAPI = async () => ({ data: computer });
  vm.runInContext('let computerSeq = 0, computerAddresses = [];', w.ctx);
  w.run('showComputer', 'alertRow', 'saveComputer', 'enterSaves');
  w.ctx.showComputer(computer);
  const rows = () => w.els['computer-alerts'].children;
  return { ...w, computer, rows };
}

test('a Popup toggle keeps the keyboard where it was', async () => {
  const w = alertsWorld({ popup: true, sound: false, sound_file: '' });
  const box = w.rows()[0].children[1];
  assert.equal(box.type, 'checkbox');
  w.doc.activeElement = box;
  w.ctx.fetchAPI = async () => { w.doc.activeElement = w.doc.body; return { data: w.computer }; };
  box.checked = false;
  await box.onchange();
  const now = w.rows()[0].children[1];
  assert.notEqual(now, box, 'the row was built again');
  assert.equal(w.doc.activeElement, now);
  assert.equal(box.disabled, false);
  assert.equal(w.els['computer-form'].disabled, false);
});

test('only the box that is saved is locked while the answer is out', async () => {
  const w = alertsWorld({ popup: true, sound: false, sound_file: '' });
  const box = w.rows()[0].children[1];
  let during;
  w.ctx.fetchAPI = async () => { during = [box.disabled, w.els['computer-form'].disabled]; return { data: w.computer }; };
  await box.onchange();
  assert.deepEqual(during, [true, false]);
});

test('the sound file is saved with Enter and keeps the keyboard', async () => {
  const w = alertsWorld({ popup: true, sound: true, sound_file: 'a.ogg' });
  const row = w.rows()[0];
  const file = row.children.at(-1);
  assert.equal(file.type, 'text');
  assert.equal(file.shown, 'a.ogg');
  file.value = 'b.ogg';
  w.doc.activeElement = file;
  const puts = [];
  w.ctx.fetchAPI = async (method, path, body) => { puts.push(body); w.doc.activeElement = w.doc.body; return { data: w.computer }; };
  file.blur = () => file.onchange();
  file.onkeydown({ key: 'Enter' });
  await tick();
  await tick();
  assert.equal(puts.length, 1);
  assert.equal(puts[0].alerts.ping.sound_file, 'b.ogg');
  assert.equal(w.doc.activeElement, w.rows()[0].children.at(-1));
});
