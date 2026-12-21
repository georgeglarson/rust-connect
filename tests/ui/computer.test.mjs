// Naming, hiding and announcing this computer, run against the functions in
// the shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, functions, queueSource, timedOut } from './world.mjs';

const tick = () => new Promise((r) => setImmediate(r));

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- This computer ---');
const section = page.slice(start, page.indexOf('// --- Pairing ---', start));

const desk = { name: 'desk', visible: true, lan: true, bluetooth: true, tray: true, browser: false, update_check: true, update: null, addresses: ['100.64.0.7'], alerts: {}, shortcuts: { state: 'off', keys: [] } };

// What the daemon holds after a change, as `finding::change` makes it.
function changed(held, { add_addresses: add = [], remove_addresses: remove = [], alerts = {}, ...rest } = {}) {
  const now = { ...held, ...rest, alerts: { ...held.alerts } };
  now.addresses = [...new Set([...now.addresses.filter((a) => !remove.includes(a)), ...add])];
  for (const [kind, change] of Object.entries(alerts)) now.alerts[kind] = { ...now.alerts[kind], ...change };
  return now;
}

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
  vm.runInContext(`${sayInSource}\n${queueSource}\n${functions('beingUsed', 'typedOtherThan', 'markRefused', 'accepted', 'putBack')}\n${section}`, ctx);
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
  assert.deepEqual(p.asked, [['GET', '/computer', null], ['PUT', '/computer', { remove_addresses: ['100.64.0.7'] }]]);
});

test('closing the section asks nothing', async () => {
  const p = open(() => desk);
  p.el('computer').open = false;
  await p.ctx.saveComputer();
  assert.deepEqual(p.asked, []);
});

test('an address to add is sent alone', async () => {
  const p = open((_, body) => changed(desk, body ?? {}));
  await p.ctx.saveComputer();
  p.el('new-address').value = ' box.example ';
  await p.ctx.addAddress();
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { add_addresses: ['box.example'] }]);
  assert.equal(p.el('computer-addresses').children.length, 2);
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
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { alerts: { ping: { sound: true } } }]);
  const set = row()[5];
  assert.equal(set.value, '/my/own.wav');
  set.value = ' ~/bell.ogg ';
  await set.onchange();
  assert.deepEqual(p.asked.at(-1)[2].alerts.ping, { sound_file: '~/bell.ogg' });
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

test('a newer version is shown with a link, until it is there', async () => {
  let update = { version: '9.1.0', url: 'https://example.org/v9.1.0' };
  const p = open(() => ({ ...desk, update }));
  p.ctx.knownDevices = [];
  await p.ctx.askRinging();
  const [link] = p.el('update').children;
  assert.equal(link.textContent, 'Rust Connect 9.1.0 is available');
  assert.deepEqual([link.href, link.target, link.rel], [update.url, '_blank', 'noreferrer']);
  // Asked again, the link with the focus stays.
  await p.ctx.askRinging();
  assert.equal(p.el('update').children[0], link);
  update = { version: '9.2.0', url: 'https://example.org/v9.2.0' };
  await p.ctx.askRinging();
  assert.match(p.el('update').children[0].textContent, /9\.2\.0/);
  update = null;
  await p.ctx.askRinging();
  assert.deepEqual(p.el('update').children, []);
});

test('an answer from before the check was turned off does not bring the line back', async () => {
  const update = { version: '9.1.0', url: 'https://example.org/v9.1.0' };
  const waiting = [];
  const p = open(() => new Promise((done) => waiting.push(done)));
  p.ctx.knownDevices = [];
  const late = p.ctx.askRinging();
  const off = p.ctx.saveComputer({ update_check: false });
  while (waiting.length < 2) await tick();
  waiting[1]({ ...desk, update_check: false });
  await off;
  waiting[0]({ ...desk, update });
  await late;
  assert.equal(p.el('update').children.length, 0);
});

test('turning the check off sends that alone, and the line goes', async () => {
  const update = { version: '9.1.0', url: 'https://example.org/v9.1.0' };
  const p = open((_, body) => ({ ...desk, update: body ? null : update, ...body }));
  await p.ctx.saveComputer();
  assert.ok(p.el('computer-update_check').checked);
  assert.equal(p.el('update').children.length, 1);
  await p.ctx.saveComputer({ update_check: false }, p.el('computer-update_check'));
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { update_check: false }]);
  assert.equal(p.el('computer-update_check').checked, false);
  assert.equal(p.el('update').children.length, 0);
});

const newer = { version: '9.1.0', url: 'https://example.org/v9.1.0' };

test('one button checks for updates, says the answer, and opens what is new', async () => {
  let answer = { version: '9.0.0', update: null, checked_at: '2026-12-19T20:00:00Z' };
  const p = open((method) => {
    if (method === 'GET') return { ...desk, update_checked: '2026-12-19T19:00:00Z' };
    if (answer instanceof Error) throw answer;
    return answer;
  });
  const opened = [];
  p.ctx.window = { open: (...how) => opened.push(how) };
  const button = p.el('check-updates');
  const failed = () => p.el('check-updates-failed').textContent;
  await p.ctx.saveComputer();
  assert.equal(button.textContent, 'Check for updates', 'nobody asked yet');
  assert.match(button.title, /^Checked at (?!Invalid)\S/);

  const checking = p.ctx.checkForUpdates();
  assert.equal(button.textContent, 'Checking…');
  // Pressed twice, it asks once. A read meanwhile is not the answer.
  const asked = p.asked.length;
  p.ctx.checkForUpdates();
  assert.equal(p.asked.length, asked);
  p.ctx.showComputer({ ...desk, update_checked: '2026-12-19T21:00:00Z' });
  assert.equal(button.textContent, 'Checking…');
  await checking;
  assert.deepEqual(p.asked[asked - 1], ['POST', '/computer/check-for-updates', null]);
  assert.equal(button.textContent, 'Up to date');
  assert.equal(button.dataset.state, 'current');
  assert.match(button.title, /^Check for updates\nChecked at ./);

  answer = new Error('no answer');
  await p.ctx.checkForUpdates();
  assert.deepEqual([button.textContent, button.dataset.state, failed()], ['Check for updates', '', 'no answer']);
  await p.ctx.saveComputer();
  assert.equal(button.textContent, 'Check for updates', 'not up to date after all');

  // Also with a clock that was set back meanwhile.
  answer = { version: '9.0.0', update: newer, checked_at: '2026-12-19T18:00:00Z' };
  await p.ctx.checkForUpdates();
  assert.deepEqual([button.textContent, failed()], ['9.1.0 available', '']);
  assert.equal(button.dataset.state, 'newer');
  assert.match(button.title, /^See what is new\nChecked at ./);

  const before = p.asked.length;
  await p.ctx.checkForUpdates();
  assert.deepEqual(opened, [[newer.url, '_blank', 'noreferrer']]);
  assert.equal(p.asked.length, before);
});

test('a desktop that is missed is told of, until it is not', async () => {
  let held = { desktop_missed: true };
  const p = open(() => ({ ...desk, ...held }));
  p.ctx.knownDevices = [];
  await p.ctx.askRinging();
  const line = () => p.el('desktop-missed').textContent;
  assert.match(line(), /^Not connected to your desktop.*systemctl --user restart rust-connect$/);
  held = { desktop_missed: false };
  await p.ctx.saveComputer();
  assert.equal(line(), '');
  held = {};
  await p.ctx.askRinging();
  assert.equal(line(), '', 'a daemon from before does not say');
});

test('of two reads at once, the older does not say again that a desktop is missed', async () => {
  const p = open(() => ({ ...desk, desktop_missed: true }));
  p.ctx.knownDevices = [];
  await p.ctx.askRinging();
  assert.notEqual(p.el('desktop-missed').textContent, '');
  const answers = [];
  p.ctx.fetchAPI = () => new Promise((resolve) => { answers.push(resolve); });
  const older = p.ctx.askRinging();
  const newer = p.ctx.askRinging();
  answers[1]({ data: { ...desk, desktop_missed: false } });
  await newer;
  assert.equal(p.el('desktop-missed').textContent, '');
  answers[0]({ data: { ...desk, desktop_missed: true } });
  await older;
  assert.equal(p.el('desktop-missed').textContent, '');
});

test('an older answer does not replace a newer one', async () => {
  let held = { update: null, update_checked: '2026-12-19T19:00:00Z' };
  const p = open((method) => (method === 'GET' ? { ...desk, ...held } : { version: '9.0.0', update: newer, checked_at: '2026-12-19T20:00:00Z' }));
  p.ctx.knownDevices = [];
  const said = () => p.el('check-updates').textContent;
  p.el('computer-update_check').checked = true;
  await p.ctx.checkForUpdates();
  assert.equal(p.el('update').children.length, 1, 'the line on top says so too');
  await p.ctx.saveComputer();
  assert.equal(said(), '9.1.0 available', 'that read was from before');

  // It was installed: the same check, seen from the new version.
  held = { update: null, update_checked: '2026-12-19T20:00:00Z' };
  await p.ctx.saveComputer();
  assert.equal(said(), 'Up to date');
});

test('what the hourly check found is on the button without a press', async () => {
  const p = open(() => ({ ...desk, update: newer, update_checked: '2026-12-19T21:00:00Z' }));
  p.ctx.knownDevices = [];
  await p.ctx.askRinging();
  assert.equal(p.el('check-updates').textContent, '9.1.0 available');
});

test('a check that was not today is shown with its date', async () => {
  const at = new Date();
  const p = open(() => ({ ...desk, update_checked: at.toISOString() }));
  await p.ctx.saveComputer();
  assert.doesNotMatch(p.el('check-updates').title, new RegExp(String(at.getFullYear())));
  const q = open(() => ({ ...desk, update_checked: '2025-03-04T12:00:00Z' }));
  await q.ctx.saveComputer();
  assert.match(q.el('check-updates').title, /2025/);
});

test('with the hourly check off, the answer to the button stays', async () => {
  const off = { ...desk, update_check: false, update_checked: null };
  const p = open((method) => (method === 'GET' ? off : { version: '9.0.0', update: null, checked_at: '2026-12-19T20:00:00Z' }));
  await p.ctx.checkForUpdates();
  await p.ctx.saveComputer();
  assert.equal(p.el('check-updates').textContent, 'Up to date');
});

// ---- the review panel's fix wave: the alert rows keep the keyboard

function alertsWorld(alert) {
  const w = world();
  const computer = { name: 'n', visible: true, tray: true, browser: true, shortcuts: {}, addresses: [], alerts: { ping: alert } };
  Object.assign(w.ctx, { showShortcuts() {}, showWays() {}, showDesktopMissed() {}, showUpdate() {}, showUpdateState() {}, EVENTS: { ping: 'Ping' }, askComputer: async () => {} });
  w.els.computer = w.node({ open: true });
  w.els['computer-form'] = w.node();
  w.ctx.fetchAPI = async () => ({ data: computer });
  vm.runInContext('let computerVisit = 0;', w.ctx);
  w.run('showComputer', 'showAddresses', 'alertRow', 'showAlertRow', 'saveComputer', 'enterSaves', 'beingUsed', 'typedOtherThan', 'markRefused', 'accepted', 'putBack');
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

test('two quick changes to one alert row go one after the other, each with its own part only', async () => {
  const w = alertsWorld({ popup: true, sound: false, sound_file: '' });
  const puts = [];
  const answers = [];
  let held = w.computer;
  w.ctx.fetchAPI = (method, path, body) => {
    puts.push(JSON.parse(JSON.stringify(body)));
    return new Promise((r) => answers.push(() => { held = changed(held, body); r({ data: held }); }));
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
  assert.deepEqual(puts, [{ alerts: { ping: { popup: false } } }, { alerts: { ping: { sound: true } } }]);
  assert.deepEqual([popup.checked, sound.checked], [false, true]);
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
  let held = desk;
  const answers = [];
  const p = open((method, body) => {
    if (method === 'GET') return held;
    return new Promise((r) => answers.push(() => { held = changed(held, body); r(held); }));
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
  assert.deepEqual(held.addresses, ['100.64.0.7', 'a', 'b']);
});

// ---- panel round 3

test('a refused sound file stays in its field, and is not sent with a box', async () => {
  let now = { popup: true, sound: true, sound_file: 'a.ogg' };
  const p = open((method, body) => {
    const sent = body?.alerts?.ping;
    if (sent?.sound_file === 'bad') throw new Error('no such file');
    if (sent) now = { ...now, ...sent };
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
  assert.deepEqual(p.asked.filter(([m]) => m === 'PUT').at(-1)[2].alerts.ping, { sound: false });
  assert.equal(p.el('computer-status').textContent, 'Saved');
  const popup = row().parts.popup;
  popup.checked = false;
  assert.equal(await popup.onchange(), true);
  assert.deepEqual(p.asked.filter(([m]) => m === 'PUT').at(-1)[2].alerts.ping, { popup: false });
  assert.deepEqual(now, { popup: false, sound: false, sound_file: 'a.ogg' });
});

test('an address added after the section was closed is sent alone too, and both stay', async () => {
  let held = desk;
  const answers = [];
  const p = open((method, body) => {
    if (method === 'GET') return held;
    return new Promise((r) => answers.push(() => { held = changed(held, body); r(held); }));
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
  assert.deepEqual(p.asked.filter(([m]) => m === 'PUT').map(([, , body]) => body), [{ add_addresses: ['a'] }, { add_addresses: ['b'] }]);
  assert.deepEqual(held.addresses, ['100.64.0.7', 'a', 'b']);
});

test('an address removed by keyboard hands the focus to the next Remove, or to Add after the last', async () => {
  let held = { ...desk, addresses: ['a', 'b'] };
  const p = open((method, body) => (held = changed(held, body ?? {})));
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
  assert.deepEqual(held.addresses, ['b']);
  assert.equal(doc.activeElement, removeOf(0), 'the Remove of b');
  assert.notEqual(doc.activeElement, first);
  // Shown again unchanged, the rows stay as they are.
  const kept = removeOf(0);
  await p.ctx.saveComputer();
  assert.equal(removeOf(0), kept);
  await kept.onclick();
  assert.deepEqual(held.addresses, []);
  assert.equal(doc.activeElement, p.el('add-address'));
});

test('a saved sound file shows what the daemon answered, also where an element has a part of its own', async () => {
  const w = world();
  // In a browser `part` is the element's DOMTokenList, not a place for a word.
  const make = w.doc.createElement;
  w.doc.createElement = (tag) => Object.defineProperty(make(tag), 'part', { get: () => ({ value: '' }), set() {} });
  const alert = { popup: true, sound: true, sound_file: 'a.ogg' };
  const computer = { name: 'n', visible: true, tray: true, browser: true, shortcuts: {}, addresses: [], alerts: { ping: alert } };
  Object.assign(w.ctx, { showShortcuts() {}, showWays() {}, showDesktopMissed() {}, showUpdate() {}, showUpdateState() {}, EVENTS: { ping: 'Ping' }, askComputer: async () => {} });
  w.els.computer = w.node({ open: true });
  vm.runInContext('let computerVisit = 0;', w.ctx);
  w.run('showComputer', 'showAddresses', 'alertRow', 'showAlertRow', 'saveComputer', 'enterSaves', 'beingUsed', 'typedOtherThan', 'markRefused', 'accepted', 'putBack');
  w.ctx.showComputer(computer);
  const file = w.els['computer-alerts'].children[0].parts.file;
  file.value = 'b.ogg';
  w.ctx.fetchAPI = async () => ({ data: { ...computer, alerts: { ping: { ...alert, sound_file: '/sounds/b.ogg' } } } });
  await file.onchange();
  assert.equal(file.value, '/sounds/b.ogg');
  assert.equal(file.shown, '/sounds/b.ogg');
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
  (await next())(desk);
  await again;
});

test('an address added and timed out that the daemon kept survives the next add, also when the read after it fails', async () => {
  for (const readFails of [false, true]) {
    let held = desk;
    let puts = 0;
    let reads = 0;
    const p = open((method, body) => {
      if (method === 'GET') {
        if (puts === 1) reads++;
        if (puts === 1 && readFails) throw timedOut();
        return held;
      }
      held = changed(held, body);
      // The first is made, but its answer never comes.
      if (++puts === 1) throw timedOut();
      return held;
    });
    await p.ctx.saveComputer();
    const field = p.el('new-address');
    field.value = '10.0.0.1';
    const first = p.ctx.addAddress();
    field.value = '10.0.0.2';
    const second = p.ctx.addAddress();
    await Promise.all([first, second]);
    assert.deepEqual([puts, reads], [2, 1], 'read once, between the two');
    assert.deepEqual(held.addresses, ['100.64.0.7', '10.0.0.1', '10.0.0.2']);
    const shown = p.el('computer-addresses').children.map((row) => row.address);
    assert.deepEqual(shown, held.addresses);
  }
});

test('what the command line changed meanwhile survives a change made on the page', async () => {
  let held = { ...desk, alerts: { ping: { popup: true, sound: true, sound_file: 'a.ogg' } } };
  const p = open((method, body) => (held = changed(held, body ?? {})));
  await p.ctx.saveComputer();
  held = changed(held, { add_addresses: ['box'], remove_addresses: ['100.64.0.7'], alerts: { ping: { sound_file: 'b.ogg' } } });
  p.el('new-address').value = '10.0.0.1';
  await p.ctx.addAddress();
  const popup = p.el('computer-alerts').children[0].parts.popup;
  popup.checked = false;
  await popup.onchange();
  assert.deepEqual(held.addresses, ['box', '10.0.0.1']);
  assert.deepEqual(held.alerts.ping, { popup: false, sound: true, sound_file: 'b.ogg' });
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

test('a computer save refused after the section was opened again goes to the Log, and the field back to the daemon\'s', async () => {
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
  (await next()).ok({ ...desk, name: 'den' });
  await again;
  assert.equal(name.value, 'den', 'what the daemon has');
  assert.ok(!name.refused);
  assert.equal(name['attr_aria-invalid'], undefined);
  assert.equal(p.ctx.beingUsed(name), false);
});

// ---- CodeRabbit on #185 and the panels after it: a save answered in a
// later opening, and the read after a save that failed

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
// Closed and opened again; resolves to the new opening's read.
async function reopen(p) {
  p.el('computer').open = false;
  await p.ctx.saveComputer();
  p.el('computer').open = true;
  return p.ctx.saveComputer();
}

test('a name saved in an earlier opening shows as the daemon has it in the next, unmarked and not in use', async () => {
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
  await tick();
  // Nothing can be typed there before its own read, which waits for the save.
  assert.equal(p.el('computer-form').disabled, true);
  put.ok({ ...desk, name: 'box' });
  await saving;
  assert.equal(p.el('computer-form').disabled, true);
  assert.equal(name.value, 'box');
  assert.equal(name.shown, 'box');
  assert.ok(!name.refused);
  assert.equal(name['attr_aria-invalid'], undefined);
  assert.equal(p.ctx.beingUsed(name), false);
  // So what the daemon has later reaches it.
  (await next()).ok({ ...desk, name: 'den' });
  await again;
  assert.equal(name.value, 'den');
  assert.equal(p.el('computer-form').disabled, false);
});

test('a name saved in an earlier opening is shown as the daemon answered, not as it was sent', async () => {
  const { p, next, name } = await byHand();
  name.value = 'box';
  const saving = p.ctx.saveComputer({ name: 'box' }, name);
  const again = reopen(p);
  (await next()).ok({ ...desk, name: 'Box' });
  await saving;
  (await next()).no(new Error('it said no'));
  await again;
  assert.equal(name.value, 'Box');
  assert.equal(name.shown, 'Box');
});

test('a name typed with spaces whose save timed out but which the daemon kept loses its mark; the failure stays said', async () => {
  const { p, next, name, status } = await byHand();
  name.value = ' study ';
  const saving = p.ctx.saveComputer({ name: 'study' }, name);
  (await next()).no(timedOut());
  const read = await next();
  assert.equal(name['attr_aria-invalid'], 'true', 'marked while the read is out');
  assert.equal(status.textContent, timedOut().message);
  read.ok({ ...desk, name: 'study' });
  assert.equal(await saving, false);
  assert.equal(name.value, 'study');
  assert.equal(name.shown, 'study');
  assert.ok(!name.refused);
  assert.equal(name['attr_aria-invalid'], undefined);
  assert.equal(status.textContent, timedOut().message);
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

test('a sound file whose save timed out but which the daemon kept loses its mark', async () => {
  let fail = false;
  let now = { popup: true, sound: true, sound_file: '/sounds/a.ogg' };
  const p = open((method, body) => {
    const sent = body?.alerts?.ping;
    if (sent) {
      now = { ...now, ...sent };
      if (fail) throw timedOut();
    }
    return { ...desk, alerts: { ping: now } };
  });
  await p.ctx.saveComputer();
  const file = p.el('computer-alerts').children[0].parts.file;
  file.type = 'text';
  file.value = '/sounds/b.ogg';
  fail = true;
  await file.onchange();
  assert.equal(file.value, '/sounds/b.ogg');
  assert.equal(file.shown, '/sounds/b.ogg');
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

test('a box refused after the section was opened again goes back, also when the read after fails', async () => {
  const { p, next, tray } = await byHand();
  tray.checked = false;
  const saving = p.ctx.saveComputer({ tray: false }, tray);
  const again = reopen(p);
  (await next()).no(new Error('read-only'));
  (await next()).no(timedOut());
  await saving;
  (await next()).no(timedOut());
  await again;
  assert.equal(tray.checked, true);
});

test('a refused name being corrected stays as typed, even where only its spaces differ from the daemon\'s', async () => {
  const { p, next, name, tray } = await byHand();
  name.value = 'study';
  const refused = p.ctx.saveComputer({ name: 'study' }, name);
  (await next()).no(timedOut());
  (await next()).no(timedOut());
  await refused;
  assert.ok(name.refused);
  name.value = 'study ';
  tray.checked = false;
  const box = p.ctx.saveComputer({ tray: false }, tray);
  (await next()).ok({ ...desk, name: 'study', tray: false });
  await box;
  assert.equal(name.value, 'study ');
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

test('a failed save stays failed whatever the read after it shows; the box shows what the daemon has', async () => {
  for (const held of [true, false]) {
    const { p, next, tray, status } = await byHand();
    tray.checked = false;
    const saving = p.ctx.saveComputer({ tray: false }, tray);
    (await next()).no(timedOut());
    (await next()).ok({ ...desk, tray: held });
    assert.equal(await saving, false);
    assert.equal(status.textContent, timedOut().message);
    assert.equal(tray.checked, held);
  }
});
