// Naming, hiding and announcing this computer, run against the functions in
// the shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, functions, queueSource } from './world.mjs';

const tick = () => new Promise((r) => setImmediate(r));

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- This computer ---');
const section = page.slice(start, page.indexOf('// --- Pairing ---', start));

const desk = { name: 'desk', visible: true, lan: true, bluetooth: true, tray: true, browser: false, addresses: ['100.64.0.7'], alerts: {}, shortcuts: { state: 'off', keys: [] } };

function open(answer) {
  const els = {};
  const node = () => ({
    style: {}, dataset: {}, children: [], value: '', textContent: '', open: true,
    setAttribute(n, v) { this[`attr_${n}`] = String(v); }, removeAttribute(n) { delete this[`attr_${n}`]; },
    append(...c) { this.children.push(...c); },
    replaceChildren(...c) { this.children = c; },
  });
  const el = (id) => (els[id] ??= node());
  const asked = [];
  const later = [];
  const ctx = vm.createContext({
    tr,
    AbortSignal,
    fetchAPI: async (method, path, body) => {
      // From the page's realm: compared as plain data.
      asked.push(JSON.parse(JSON.stringify([method, path, body ?? null])));
      return { data: await answer(method, body) };
    },
    document: { getElementById: el, createElement: node },
    setTimeout: (what) => later.push(what),
    logEvent() {},
  });
  // The queue and the helpers the section shares with the settings.
  vm.runInContext(`${sayInSource}\n${queueSource}\n${functions('beingUsed', 'asSent', 'typedOtherThan', 'kept', 'markRefused', 'accepted', 'putBack')}\n${section}`, ctx);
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

test('a read and then a save are answered in order, each shown', async () => {
  const waiting = [];
  const p = open(() => new Promise((done) => waiting.push(done)));
  const first = p.ctx.saveComputer();
  const second = p.ctx.saveComputer({ name: 'new' });
  while (!waiting.length) await tick();
  assert.equal(waiting.length, 1, 'the save waits for the read');
  waiting[0](desk);
  await first;
  assert.equal(p.el('computer-name').value, 'desk');
  while (waiting.length < 2) await tick();
  waiting[1]({ ...desk, name: 'new' });
  await second;
  assert.equal(p.el('computer-name').value, 'new');
  assert.equal(p.el('computer-form').disabled, false);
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

test('saving a box locks only that box, and a refusal answered first is followed by Saved', async () => {
  const waiting = [];
  const p = open(() => new Promise((done, fail) => waiting.push({ done, fail })));
  const form = p.el('computer-form');
  form.disabled = false;
  const tray = p.el('computer-tray');
  const name = p.el('computer-name');
  name.type = 'text';
  name.value = 'x'.repeat(40);
  const first = p.ctx.saveComputer({ name: name.value }, name);
  const second = p.ctx.saveComputer({ tray: false }, tray);
  assert.deepEqual([form.disabled, name.disabled, tray.disabled], [false, true, true]);
  while (!waiting.length) await tick();
  waiting[0].fail(new Error('too long'));
  // The read after the refusal comes in the refusal's own turn.
  while (waiting.length < 2) await tick();
  waiting[1].done(desk);
  await first;
  assert.equal(p.el('computer-status').textContent, 'too long');
  while (waiting.length < 3) await tick();
  waiting[2].done({ ...desk, tray: false });
  await second;
  assert.equal(p.el('computer-status').textContent, 'Saved');
  assert.deepEqual([name.disabled, tray.disabled], [false, false]);
  assert.equal(name.value, 'x'.repeat(40), 'the refused name stays to be corrected');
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

test('after two Enter saves in a row only the newer takes the keyboard back, and nothing does once the section is closed', async () => {
  const answers = [];
  // As the daemon answers: with the alert whose sound file is saved.
  const held = { ...desk, alerts: { call: { popup: true, sound: true, sound_file: '/b.ogg' } } };
  const p = open(() => new Promise((r) => answers.push(() => r(held))));
  vm.runInContext(functions('enterSaves'), p.ctx);
  const body = {};
  Object.assign(p.ctx.document, { body, activeElement: body });
  const field = (id, change) => {
    const f = p.el(id);
    Object.assign(f, { type: 'text', value: '', shown: '' });
    f.focus = () => { p.ctx.document.activeElement = f; };
    f.onchange = () => p.ctx.saveComputer(change(f), f);
    // Leaving a changed field fires its change; the page has the focus then.
    f.blur = () => { p.ctx.document.activeElement = body; f.onchange(); };
    return f;
  };
  const name = field('computer-name', (f) => ({ name: f.value }));
  const sound = field('alert-sound', (f) => ({ alerts: { call: { sound_file: f.value } } }));
  sound.kind = 'call';
  sound.dataset.part = 'file';
  name.focus();
  name.value = 'one';
  p.ctx.enterSaves(name, {});
  sound.focus();
  sound.value = '/b.ogg';
  p.ctx.enterSaves(sound, {});
  while (!answers.length) await tick();
  answers.shift()();
  while (!answers.length) await tick();
  assert.notEqual(p.ctx.document.activeElement, name, 'the first answer leaves the keyboard alone');
  answers.shift()();
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(p.ctx.document.activeElement, sound);
  // The section is closed before the answer.
  name.focus();
  name.value = 'two';
  p.ctx.enterSaves(name, {});
  p.el('computer').open = false;
  while (!answers.length) await tick();
  answers.shift()();
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(p.ctx.document.activeElement, body);
});

test('a box that was not saved goes back to what the daemon confirmed, even when the read after it fails', async () => {
  let reads = 0;
  const p = open((method, body) => {
    if (method === 'GET' && reads++) throw new Error('gone');
    if (body?.tray === false) throw new Error('read-only');
    return { ...desk, ...body };
  });
  await p.ctx.saveComputer();
  const tray = p.el('computer-tray');
  const visible = p.el('computer-visible');
  tray.type = visible.type = 'checkbox';
  assert.equal(tray.checked, true);
  // Another save answered meanwhile shows the box as the daemon has it.
  tray.checked = false;
  visible.checked = false;
  await Promise.all([p.ctx.saveComputer({ tray: false }, tray), p.ctx.saveComputer({ visible: false }, visible)]);
  assert.equal(tray.checked, true);
  assert.equal(visible.checked, false);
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
  let now = ping;
  const p = open((method, body) => {
    if (refuse && method === 'PUT') throw new Error('no such file');
    if (body) now = { ...now, ...body.alerts.ping };
    return { ...desk, alerts: { ping: now } };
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
  Object.assign(w.ctx, { showShortcuts() {}, showWays() {}, EVENTS: { ping: 'Ping' }, askComputer: async () => {} });
  w.els.computer = w.node({ open: true });
  w.els['computer-form'] = w.node();
  w.ctx.fetchAPI = async () => ({ data: computer });
  vm.runInContext('let computerAddresses = [], computerVisit = 0;', w.ctx);
  w.run('showComputer', 'showAddresses', 'alertRow', 'showAlertRow', 'keepComputer', 'saveComputer', 'enterSaves', 'beingUsed', 'asSent', 'typedOtherThan', 'kept', 'markRefused', 'accepted', 'putBack');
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
  assert.equal(now, box, 'the row is changed in place, not built again');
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

// ---- one save at a time

test('two quick changes to one alert row: the second sends what the row shows', async () => {
  const w = alertsWorld({ popup: true, sound: false, sound_file: '' });
  const puts = [];
  const answers = [];
  w.ctx.fetchAPI = (method, path, body) => {
    puts.push(JSON.parse(JSON.stringify(body)));
    return new Promise((r) => answers.push(() => r({ data: { ...w.computer, alerts: { ping: body.alerts.ping } } })));
  };
  const [, popup, , sound] = w.rows()[0].children;
  popup.checked = false;
  const first = popup.onchange();
  await tick();
  // Sound is ticked while the first is out.
  sound.checked = true;
  const second = sound.onchange();
  await tick();
  assert.equal(puts.length, 1, 'the second waits for the first answer');
  let over = false;
  Promise.all([first, second]).then(() => { over = true; });
  while (!over) { await tick(); answers.shift()?.(); }
  assert.equal(puts.length, 2);
  assert.deepEqual([puts[1].alerts.ping.popup, puts[1].alerts.ping.sound], [false, true]);
});

test('a name typed while a box save is answered stays', async () => {
  let answer;
  const p = open((method, body) => (method === 'GET' ? desk : new Promise((r) => { answer = () => r({ ...desk, ...body }); })));
  const name = p.el('computer-name');
  name.type = 'text';
  await p.ctx.saveComputer();
  assert.equal(name.value, 'desk');
  const tray = p.el('computer-tray');
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  name.value = 'new na';
  while (!answer) await tick();
  answer();
  await saving;
  assert.equal(name.value, 'new na');
  assert.equal(p.el('computer-tray').checked, false);
});

test('a refused name is sent again with Enter, unchanged, and keeps the keyboard', async () => {
  let refuse = true;
  const p = open((method, body) => {
    if (method === 'PUT' && refuse) throw new Error('too long');
    return { ...desk, ...body };
  });
  vm.runInContext(functions('enterSaves'), p.ctx);
  p.ctx.document.body = {};
  const name = p.el('computer-name');
  name.type = 'text';
  await p.ctx.saveComputer();
  name.value = 'x'.repeat(40);
  name.onchange = () => p.ctx.saveComputer({ name: name.value.trim() }, name);
  // Unchanged since its change event, the browser fires none on leaving.
  name.blur = () => { p.ctx.document.activeElement = p.ctx.document.body; };
  name.focus = () => { p.ctx.document.activeElement = name; };
  name.focus();
  await name.onchange();
  assert.equal(p.el('computer-status').textContent, 'too long');
  refuse = false;
  p.ctx.enterSaves(name, {});
  for (let i = 0; i < 5; i++) await tick();
  assert.deepEqual(p.asked.filter(([method]) => method === 'PUT').length, 2);
  assert.equal(p.ctx.document.activeElement, name);
  assert.equal(p.el('computer-status').textContent, 'Saved');
});

test('two quick address adds both stay', async () => {
  let addresses = ['100.64.0.7'];
  const answers = [];
  const p = open((method, body) => {
    if (method === 'GET') return { ...desk, addresses };
    return new Promise((r) => answers.push(() => { addresses = body.addresses; r({ ...desk, addresses }); }));
  });
  await p.ctx.saveComputer();
  const field = p.el('new-address');
  field.value = 'a';
  const first = p.ctx.addAddress();
  field.value = 'b';
  const second = p.ctx.addAddress();
  let over = false;
  Promise.all([first, second]).then(() => { over = true; });
  while (!over) { await tick(); answers.shift()?.(); }
  assert.deepEqual([...addresses], ['100.64.0.7', 'a', 'b']);
});

// ---- panel round 3

test('a refused sound file stays in its field, and the boxes send the last accepted one', async () => {
  let now = { popup: true, sound: true, sound_file: 'a.ogg' };
  const p = open((method, body) => {
    const sent = body?.alerts?.ping;
    if (sent?.sound_file === 'bad') throw new Error('no such file');
    if (sent) now = sent;
    return { ...desk, alerts: { ping: now } };
  });
  await p.ctx.saveComputer();
  const row = () => p.el('computer-alerts').children[0];
  const file = row().parts.file;
  file.type = 'text';
  file.value = 'bad';
  await file.onchange();
  assert.equal(file.value, 'bad', 'kept to be corrected');
  assert.equal(p.el('computer-status').textContent, 'no such file');
  const sound = row().parts.sound;
  sound.checked = false;
  assert.equal(await sound.onchange(), true);
  assert.deepEqual(p.asked.filter(([m]) => m === 'PUT').at(-1)[2].alerts.ping, { popup: true, sound: false, sound_file: 'a.ogg' });
  assert.equal(p.el('computer-status').textContent, 'Saved');
  const popup = row().parts.popup;
  popup.checked = false;
  assert.equal(await popup.onchange(), true);
  assert.deepEqual(p.asked.filter(([m]) => m === 'PUT').at(-1)[2].alerts.ping, { popup: false, sound: false, sound_file: 'a.ogg' });
});

test('an address change answered after the section was closed still counts for the next one', async () => {
  let addresses = ['100.64.0.7'];
  const answers = [];
  const p = open((method, body) => {
    if (method === 'GET') return { ...desk, addresses };
    return new Promise((r) => answers.push(() => { addresses = body.addresses; r({ ...desk, addresses }); }));
  });
  await p.ctx.saveComputer();
  const field = p.el('new-address');
  field.value = 'a';
  const first = p.ctx.addAddress();
  p.el('computer').open = false;
  field.value = 'b';
  const second = p.ctx.addAddress();
  let over = false;
  Promise.all([first, second]).then(() => { over = true; });
  while (!over) { await tick(); answers.shift()?.(); }
  assert.deepEqual(p.asked.filter(([m]) => m === 'PUT').at(-1)[2].addresses, ['100.64.0.7', 'a', 'b']);
});

test('an address removed by keyboard hands the focus to the next Remove, or to Add after the last', async () => {
  let addresses = ['a', 'b'];
  const p = open((method, body) => {
    if (body) addresses = body.addresses;
    return { ...desk, addresses };
  });
  const doc = p.ctx.document;
  const make = doc.createElement;
  const focusable = (el) => Object.assign(el, { focus() { doc.activeElement = this; } });
  doc.createElement = (tag) => focusable(make(tag));
  focusable(p.el('add-address'));
  await p.ctx.saveComputer();
  const removeOf = (i) => p.el('computer-addresses').children[i].children[1];
  const first = removeOf(0);
  first.focus();
  await first.onclick();
  assert.deepEqual(addresses, ['b']);
  assert.equal(doc.activeElement, removeOf(0), 'the Remove of b');
  assert.notEqual(doc.activeElement, first);
  // Shown again unchanged, the rows stay as they are.
  const kept = removeOf(0);
  await p.ctx.saveComputer();
  assert.equal(removeOf(0), kept);
  await kept.onclick();
  assert.deepEqual(addresses, []);
  assert.equal(doc.activeElement, p.el('add-address'));
});

test('a saved sound file shows what was sent, also where an element has a part of its own', async () => {
  const w = world();
  // In a browser `part` is the element's DOMTokenList, not a place for a word.
  const make = w.doc.createElement;
  w.doc.createElement = (tag) => Object.defineProperty(make(tag), 'part', { get: () => ({ value: '' }), set() {} });
  const alert = { popup: true, sound: true, sound_file: 'a.ogg' };
  const computer = { name: 'n', visible: true, tray: true, browser: true, shortcuts: {}, addresses: [], alerts: { ping: alert } };
  Object.assign(w.ctx, { showShortcuts() {}, showWays() {}, EVENTS: { ping: 'Ping' }, askComputer: async () => {} });
  w.els.computer = w.node({ open: true });
  vm.runInContext('let computerAddresses = [], computerVisit = 0;', w.ctx);
  w.run('showComputer', 'showAddresses', 'alertRow', 'showAlertRow', 'keepComputer', 'saveComputer', 'enterSaves', 'beingUsed', 'asSent', 'typedOtherThan', 'kept', 'markRefused', 'accepted', 'putBack');
  w.ctx.showComputer(computer);
  const file = w.els['computer-alerts'].children[0].parts.file;
  file.value = 'b.ogg';
  w.ctx.fetchAPI = async (method, path, body) => ({ data: { ...computer, alerts: { ping: body?.alerts?.ping ?? alert } } });
  await file.onchange();
  assert.equal(file.value, 'b.ogg');
  assert.equal(file.shown, 'b.ogg');
});

test('a computer save clears the line when it starts, and a refused name is marked invalid until it is saved', async () => {
  const answers = [];
  const p = open((method) => new Promise((ok, no) => answers.push({ method, ok, no })));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const status = p.el('computer-status');
  status.textContent = 'too long';
  const name = p.el('computer-name');
  name.type = 'text';
  name.value = 'x'.repeat(40);
  const first = p.ctx.saveComputer({ name: name.value }, name);
  assert.equal(status.textContent, '', 'cleared before the answer');
  (await next()).no(new Error('too long'));
  // The read after the refusal.
  (await next()).ok(desk);
  await first;
  assert.equal(name['attr_aria-invalid'], 'true');
  name.value = 'short';
  const second = p.ctx.saveComputer({ name: 'short' }, name);
  (await next()).ok({ ...desk, name: 'short' });
  await second;
  assert.equal(name['attr_aria-invalid'], undefined);
});

// ---- the follow-up to #184: visits of the section, and a change the daemon kept

test('an answer from an earlier opening of the section paints nothing in the next one', async () => {
  const answers = [];
  const p = open((method) => new Promise((ok) => answers.push(ok)));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const section = p.el('computer');
  const form = p.el('computer-form');
  const status = p.el('computer-status');
  const first = p.ctx.saveComputer();
  const late = await next();
  section.open = false;
  await p.ctx.saveComputer();
  section.open = true;
  const second = p.ctx.saveComputer();
  status.textContent = 'from the second';
  late({ ...desk, name: 'old', addresses: ['10.0.0.1'] });
  await first;
  assert.equal(p.el('computer-name').value, '', 'not painted');
  assert.equal(form.disabled, true, 'not unlocked');
  assert.equal(status.textContent, 'from the second');
  assert.deepEqual([...vm.runInContext('computerAddresses', p.ctx)], ['10.0.0.1'], 'what the daemon holds is kept');
  (await next())(desk);
  await second;
  assert.equal(p.el('computer-name').value, 'desk');
  assert.equal(form.disabled, false);
});

test('a question about the ways asked in an earlier opening paints nothing in the next', async () => {
  const answers = [];
  const p = open(() => new Promise((ok) => answers.push(ok)));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const section = p.el('computer');
  const opening = p.ctx.saveComputer();
  (await next())(desk);
  await opening;
  const asking = p.ctx.askComputer();
  const late = await next();
  section.open = false;
  await p.ctx.saveComputer();
  section.open = true;
  const again = p.ctx.saveComputer();
  late({ ...desk, lan: false, addresses: ['10.0.0.2'] });
  await asking;
  assert.equal(p.el('computer-lan').checked, true, 'not painted');
  assert.deepEqual([...vm.runInContext('computerAddresses', p.ctx)], ['10.0.0.2']);
  (await next())(desk);
  await again;
});

test('an address added and timed out that the daemon kept is in the next add', async () => {
  const puts = [];
  let held = ['100.64.0.7'];
  const p = open((method, body) => {
    if (method === 'PUT') {
      puts.push(body.addresses);
      held = body.addresses;
      // The first is made, but its answer never comes.
      if (puts.length === 1) { const e = new Error('The daemon did not answer in 30 seconds.'); throw e; }
    }
    return { ...desk, addresses: held };
  });
  await p.ctx.saveComputer();
  const add = (address) => p.ctx.saveComputer(() => ({ addresses: [...vm.runInContext('computerAddresses', p.ctx), address] }));
  const first = add('10.0.0.1');
  const second = add('10.0.0.2');
  // Closed meanwhile: nothing is shown, and the list is kept all the same.
  p.el('computer').open = false;
  // Kept by the daemon although its answer never came: saved.
  assert.equal(await first, true);
  assert.equal(await second, true);
  assert.deepEqual(puts, [['100.64.0.7', '10.0.0.1'], ['100.64.0.7', '10.0.0.1', '10.0.0.2']]);
});

// ---- round 2 after #185

test('a refused computer save says so and puts the box back before the read after it is answered', async () => {
  const answers = [];
  const p = open((method, body) => new Promise((ok, no) => answers.push({ method, ok, no })));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const opening = p.ctx.saveComputer();
  (await next()).ok(desk);
  await opening;
  const tray = p.el('computer-tray');
  tray.type = 'checkbox';
  tray.checked = false;
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).no(new Error('read-only'));
  const read = await next();
  assert.equal(read.method, 'GET');
  assert.equal(p.el('computer-status').textContent, 'read-only', 'said while the read is out');
  assert.equal(tray.checked, true, 'put back while the read is out');
  read.ok(desk);
  await saving;
});

test('a computer save refused after the section was opened again marks nothing and goes to the Log', async () => {
  const answers = [];
  const p = open((method) => new Promise((ok, no) => answers.push({ method, ok, no })));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const events = [];
  p.ctx.logEvent = (type, text) => events.push([type, text]);
  const opening = p.ctx.saveComputer();
  (await next()).ok(desk);
  await opening;
  const name = p.el('computer-name');
  name.type = 'text';
  name.value = 'x'.repeat(40);
  const saving = p.ctx.saveComputer({ name: name.value }, name);
  // Closed and opened again before the answer.
  p.el('computer').open = false;
  await p.ctx.saveComputer();
  p.el('computer').open = true;
  const again = p.ctx.saveComputer();
  (await next()).no(new Error('too long'));
  (await next()).ok(desk);
  await saving;
  assert.ok(!name.refused, 'not marked refused');
  assert.equal(name['attr_aria-invalid'], undefined);
  assert.equal(events.length, 1);
  assert.equal(events[0][0], 'API_ERROR');
  assert.match(events[0][1], /too long/);
  (await next()).ok(desk);
  await again;
});

// ---- CodeRabbit on #185 and the panels after it: saves across openings,
// and saves the daemon kept although they failed

// The section opened, with each answer after that given by hand.
async function byHand() {
  const answers = [];
  const p = open((method) => new Promise((ok, no) => answers.push({ method, ok, no })));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const opening = p.ctx.saveComputer();
  (await next()).ok(desk);
  await opening;
  const name = p.el('computer-name');
  name.type = 'text';
  const tray = p.el('computer-tray');
  tray.type = 'checkbox';
  return { p, next, name, tray, status: p.el('computer-status') };
}
const timedOut = () => new Error('The daemon did not answer in time');
// Closed and opened again; resolves to the new opening's read.
async function reopen(p) {
  p.el('computer').open = false;
  await p.ctx.saveComputer();
  p.el('computer').open = true;
  return p.ctx.saveComputer();
}

test('a name saved in an earlier opening neither repaints the field nor clears its mark in the next', async () => {
  const { p, next, name } = await byHand();
  // Refused once, so marked.
  name.value = 'x'.repeat(40);
  const refused = p.ctx.saveComputer({ name: name.value }, name);
  (await next()).no(new Error('too long'));
  (await next()).ok(desk);
  await refused;
  assert.equal(name['attr_aria-invalid'], 'true');
  // Sent trimmed, as the field's onchange does.
  name.value = ' box ';
  const saving = p.ctx.saveComputer({ name: 'box' }, name);
  const again = reopen(p);
  const put = await next();
  assert.equal(put.method, 'PUT');
  put.ok({ ...desk, name: 'box' });
  await saving;
  const read = await next();
  assert.equal(read.method, 'GET');
  read.no(new Error('it said no'));
  await again;
  assert.equal(name.value, ' box ', 'not repainted');
  assert.equal(name['attr_aria-invalid'], 'true', 'not marked accepted by the old save');
  assert.ok(name.refused);
  assert.equal(name.shown, 'box', 'what the daemon has is what the field is compared with');
});

test('a name saved in an earlier opening is compared with what the daemon answered, not what was sent', async () => {
  const { p, next, name } = await byHand();
  name.value = 'box';
  const saving = p.ctx.saveComputer({ name: 'box' }, name);
  const again = reopen(p);
  (await next()).ok({ ...desk, name: 'Box' });
  await saving;
  assert.equal(name.shown, 'Box');
  assert.equal(name.value, 'box', 'the value is the newer opening\'s');
  (await next()).no(new Error('it said no'));
  await again;
});

test('a name typed with spaces whose save timed out but which the daemon kept counts as saved', async () => {
  const { p, next, name, status } = await byHand();
  name.value = ' study ';
  const saving = p.ctx.saveComputer({ name: 'study' }, name);
  (await next()).no(timedOut());
  const read = await next();
  assert.equal(name['attr_aria-invalid'], 'true', 'marked while the read is out');
  assert.equal(status.textContent, timedOut().message);
  read.ok({ ...desk, name: 'study' });
  assert.equal(await saving, true, 'kept is saved');
  assert.equal(name.value, 'study');
  assert.equal(name.shown, 'study');
  assert.ok(!name.refused);
  assert.equal(name['attr_aria-invalid'], undefined);
  assert.equal(status.textContent, 'Saved');
});

test('a name that differs from what the daemon kept is left as typed, and stays marked', async () => {
  const { p, next, name } = await byHand();
  name.value = 'study';
  const saving = p.ctx.saveComputer({ name: 'study' }, name);
  (await next()).no(timedOut());
  (await next()).ok({ ...desk, name: 'den' });
  assert.equal(await saving, false);
  assert.equal(name.value, 'study');
  assert.equal(name.shown, 'desk');
  assert.ok(name.refused);
  assert.equal(name['attr_aria-invalid'], 'true');
});

test('a sound file whose save timed out but which the daemon kept is shown as saved', async () => {
  let fail = false;
  let now = { popup: true, sound: true, sound_file: 'a.ogg' };
  const p = open((method, body) => {
    const sent = body?.alerts?.ping;
    if (sent) {
      now = sent;
      if (fail) throw timedOut();
    }
    return { ...desk, alerts: { ping: now } };
  });
  await p.ctx.saveComputer();
  const file = p.el('computer-alerts').children[0].parts.file;
  file.type = 'text';
  file.value = 'b.ogg';
  fail = true;
  await file.onchange();
  assert.equal(file.value, 'b.ogg');
  assert.equal(file.shown, 'b.ogg');
  assert.ok(!file.refused);
  assert.equal(file['attr_aria-invalid'], undefined);
});

test('a name still being saved waits for its own answer, even one that matches it', async () => {
  const { p, next, name, tray } = await byHand();
  name.value = 'study';
  p.ctx.markRefused(name);
  tray.checked = false;
  const box = p.ctx.saveComputer({ tray: false }, tray);
  const naming = p.ctx.saveComputer({ name: 'study' }, name);
  // The box's answer comes while the name waits its turn.
  (await next()).ok({ ...desk, tray: false, name: 'study' });
  await box;
  assert.equal(name.shown, 'desk', 'not taken from another answer');
  assert.equal(name['attr_aria-invalid'], 'true');
  (await next()).ok({ ...desk, tray: false, name: 'study' });
  await naming;
  assert.equal(name.shown, 'study');
  assert.equal(name['attr_aria-invalid'], undefined);
});

test('a name being typed keeps its spaces when another save is answered', async () => {
  const { p, next, name, tray } = await byHand();
  // Not saved: only typed, a space after what the daemon has.
  name.value = 'desk ';
  tray.checked = false;
  const box = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).ok({ ...desk, tray: false });
  await box;
  assert.equal(name.value, 'desk ');
  assert.equal(name.shown, 'desk');
});

test('a read after a failed save that shows it was not kept leaves the failure said', async () => {
  const { p, next, tray, status } = await byHand();
  tray.checked = false;
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).no(new Error('read-only'));
  (await next()).ok(desk);
  assert.equal(await saving, false);
  assert.equal(status.textContent, 'read-only');
  // Kept by the daemon after all: the line agrees.
  tray.checked = false;
  const again = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).no(timedOut());
  (await next()).ok({ ...desk, tray: false });
  assert.equal(await again, true);
  assert.equal(status.textContent, 'Saved');
  assert.equal(tray.checked, false);
});

test('a save kept after a failure, read in a later opening, says nothing there', async () => {
  const { p, next, tray, status } = await byHand();
  tray.checked = false;
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  const again = reopen(p);
  status.textContent = 'from the second';
  (await next()).no(timedOut());
  (await next()).ok({ ...desk, tray: false });
  assert.equal(await saving, true, 'kept all the same');
  assert.equal(status.textContent, 'from the second');
  (await next()).ok({ ...desk, tray: false });
  await again;
});

test('a late Saved is said only over the failure that save wrote', async () => {
  const { p, next, tray, status } = await byHand();
  tray.checked = false;
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).no(timedOut());
  const read = await next();
  // Something else said meanwhile on the same line.
  status.textContent = 'another failure';
  read.ok({ ...desk, tray: false });
  assert.equal(await saving, true);
  assert.equal(status.textContent, 'another failure');
});

test('an address added and timed out that the daemon kept empties the box', async () => {
  const { p, next } = await byHand();
  const box = p.el('new-address');
  box.value = 'box.example';
  const adding = p.ctx.addAddress();
  (await next()).no(timedOut());
  (await next()).ok({ ...desk, addresses: [...desk.addresses, 'box.example'] });
  await adding;
  assert.equal(box.value, '');
});

test('keyboard shortcuts turned on and timed out make no claim: the box shows what the daemon has', async () => {
  const { p, next, status } = await byHand();
  const box = p.el('computer-shortcuts');
  box.type = 'checkbox';
  box.checked = true;
  // The daemon answers with what the desktop has, not with a yes or no.
  const saving = p.ctx.saveComputer({ shortcuts: true }, box);
  (await next()).no(timedOut());
  (await next()).ok({ ...desk, shortcuts: { state: 'on', keys: [] } });
  assert.equal(await saving, false);
  assert.equal(status.textContent, timedOut().message);
});

test('a failure said in one opening is not turned into Saved in the next', async () => {
  const { p, next, tray, status } = await byHand();
  tray.checked = false;
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).no(timedOut());
  const read = await next();
  // Opened again while the read after the failure is out: its line still
  // says the failure until the new opening's own read is answered.
  const again = reopen(p);
  read.ok({ ...desk, tray: false });
  assert.equal(await saving, true);
  assert.equal(status.textContent, timedOut().message);
  (await next()).ok({ ...desk, tray: false });
  await again;
});

test('what was sent and what the daemon holds compare only when they are of one kind', () => {
  const { ctx } = open(() => desk);
  // "", null and absent are one value.
  assert.equal(ctx.kept({ a: '' }, { a: null }), true);
  assert.equal(ctx.kept({ a: null }, {}), true);
  // A value where an object is held, or an object where a value is, is not kept.
  assert.equal(ctx.kept({ shortcuts: true }, { shortcuts: { state: 'on', keys: [] } }), false);
  assert.equal(ctx.kept({ alerts: { call: { sound_file: '' } } }, { alerts: { call: 'x' } }), false);
  assert.equal(ctx.kept({ alerts: {} }, { alerts: 'x' }), false);
  assert.equal(ctx.kept({ addresses: ['a'] }, { addresses: ['a'] }), true);
  assert.equal(ctx.kept({ addresses: ['a'] }, { addresses: { 0: 'a' } }), false);
});
