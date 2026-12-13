// Naming, hiding and announcing this computer, run against the functions in
// the shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- This computer ---');
const section = page.slice(start, page.indexOf('// --- Pairing ---', start));

const desk = { name: 'desk', visible: true, tray: true, browser: false, addresses: ['100.64.0.7'], alerts: {}, shortcuts: { state: 'off', keys: [] } };

function open(answer) {
  const els = {};
  const node = () => ({
    style: {}, children: [], value: '', textContent: '', open: true,
    append(...c) { this.children.push(...c); },
    replaceChildren(...c) { this.children = c; },
  });
  const el = (id) => (els[id] ??= node());
  const asked = [];
  const ctx = vm.createContext({
    fetchAPI: async (method, path, body) => {
      // From the page's realm: compared as plain data.
      asked.push(JSON.parse(JSON.stringify([method, path, body ?? null])));
      return { data: await answer(method, body) };
    },
    document: { getElementById: el, createElement: node },
  });
  vm.runInContext(section, ctx);
  return { ctx, el, asked };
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

test('shortcuts show their keys once the desktop has them', async () => {
  let shortcuts = { state: 'asked', keys: [] };
  const p = open(() => ({ ...desk, shortcuts }));
  await p.ctx.saveComputer({ shortcuts: true });
  assert.deepEqual(p.asked.at(-1), ['PUT', '/computer', { shortcuts: true }]);
  assert.ok(p.el('computer-shortcuts').checked);
  shortcuts = { state: 'on', keys: [{ does: 'Ring S21', keys: 'Meta+R' }] };
  p.el('computer-name').value = 'being typed';
  await p.ctx.askShortcuts();
  const lines = p.el('computer-shortcut-keys').children.map((line) => line.textContent);
  assert.equal(lines[1], 'Meta+R: Ring S21');
  assert.equal(p.el('computer-name').value, 'being typed');
  shortcuts = { state: 'refused', keys: [] };
  await p.ctx.askShortcuts();
  assert.equal(p.el('computer-shortcuts').checked, false);
  p.el('computer').open = false;
  await p.ctx.askShortcuts();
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
    assert.ok(section.includes(`            ${name}: '`), name);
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
