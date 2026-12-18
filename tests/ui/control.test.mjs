// The touchpad, keyboard and slide remote for a device, run against the
// functions in the shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world } from './world.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Control ---');
const section = page.slice(start, page.indexOf('// --- Custom Forms ---', start));
const settled = () => new Promise((done) => setImmediate(done));

function open({ device = { device_type: 'phone' }, ready = true, fails } = {}) {
  const elements = {};
  const element = (id) => (elements[id] ??= {
    textContent: '', value: '', heard: {},
    addEventListener(name, f) { this.heard[name] = f; },
  });
  const asked = [];
  const timers = [];
  const held = []; // answers that wait
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'd',
    fetchAPI: async (method, path, body) => {
      if (method === 'GET') return { data: path.endsWith('remotekeyboard') ? { ready } : device };
      asked.push(JSON.parse(JSON.stringify(body)));
      if (ctx.slow) await new Promise((done) => held.push(done));
      if (fails) throw new Error(fails);
    },
    setTimeout: (f, after) => timers.push({ f, after }),
    clearTimeout: (id) => { if (id) timers[id - 1].f = () => {}; },
    document: { getElementById: element, pointerLockElement: null, addEventListener(name, f) { this[name] = f; } },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  const pad = element('touchpad');
  const field = element('typed-there');
  const key = (name, more = {}) => {
    let kept = true;
    field.heard.keydown({ key: name, target: field, preventDefault() { kept = false; }, ...more });
    return kept;
  };
  const mouse = (name, x = 0, y = 0, button = 0) => pad.heard[name]({
    clientX: x, clientY: y, movementX: x, movementY: y, button, target: pad, pointerId: 1,
  });
  const wheel = (deltaY, deltaMode = 0) => pad.heard.wheel({ deltaX: 0, deltaY, deltaMode, preventDefault() {} });
  return { ctx, element, asked, timers, held, pad, field, key, mouse, wheel };
}
const click = (button) => ({ action: 'click', button });
const typed = (key, special_key = 0, held = {}) => ({
  key, special_key, shift: false, ctrl: false, alt: false, super_key: false, ...held,
});

test('text goes as it appears, other keys as keys', async () => {
  const p = open();
  assert.ok(p.key('é') && p.key('Shift') && p.key('Dead') && p.key('v', { ctrlKey: true }));
  p.field.heard.input({ type: 'input', data: 'é', inputType: 'insertText' });
  // An input method: only what it ends with.
  p.field.heard.input({ type: 'input', data: 'ni', isComposing: true });
  p.field.heard.compositionend({ type: 'compositionend', data: '你' });
  p.field.heard.input({ type: 'input', data: '你', inputType: 'insertFromComposition' });
  p.field.heard.paste({ clipboardData: { getData: (kind) => (kind === 'text/plain' ? 'pasted\r\ntext\n' : '') } });
  for (const data of [null, 'pasted text']) p.field.heard.input({ type: 'input', data, inputType: 'insertFromPaste' });
  p.field.heard.input({ type: 'input', data: null, inputType: 'deleteContentBackward' });
  assert.ok(p.key('Backspace'));
  assert.ok(!p.key('Tab'));
  assert.ok(p.key('Tab', { shiftKey: true }), 'leaves the field');
  // AltGr, which some browsers say is Ctrl and Alt.
  const isAltGr = { ctrlKey: true, altKey: true, getModifierState: (name) => name === 'AltGraph' };
  assert.ok(p.key('ę', isAltGr));
  assert.ok(!p.key('F5'));
  assert.ok(!p.key('A', { ctrlKey: true, shiftKey: true }));
  p.field.value = 'sent';
  p.key('Enter');
  assert.equal(p.field.value, '');
  await settled();
  assert.deepEqual(p.asked, [
    typed('é'), typed('你'), typed('pasted text'), typed('', 1), typed('', 2), typed('', 25),
    typed('a', 0, { ctrl: true, shift: true }), typed('', 12),
  ]);
});

test('a short press is a click, a long one holds until it ends', async () => {
  const p = open();
  p.mouse('pointerdown', 5, 5);
  p.mouse('pointermove', 6, 5);
  p.mouse('pointerup', 6, 5);
  p.mouse('pointerdown', 5, 5, 2);
  p.mouse('pointerup', 5, 5, 2);
  await settled();
  assert.deepEqual(p.asked.splice(0), [{ action: 'move', dx: 1, dy: 0 }, click('single'), click('right')]);

  p.mouse('pointerdown', 5, 5);
  assert.equal(p.timers.at(-1).after, 500);
  p.timers.at(-1).f();
  p.mouse('pointermove', 15, 5);
  p.mouse('pointerup', 15, 5);
  await settled();
  assert.deepEqual(p.asked.splice(0), [click('hold'), { action: 'move', dx: 10, dy: 0 }, click('release')]);

  // Moving the pointer is no click, nor does it hold.
  p.mouse('pointermove', 1, 1);
  p.mouse('pointerdown', 0, 0);
  p.mouse('pointermove', 20, 0);
  p.timers.at(-1).f();
  p.mouse('pointerup', 20, 0);
  await settled();
  assert.deepEqual(p.asked, [{ action: 'move', dx: 20, dy: 0 }]);
});

test('the whole mouse moves without a press, and drags with one', async () => {
  const p = open();
  p.ctx.document.pointerLockElement = p.pad;
  p.mouse('pointermove', 7, -2);
  p.mouse('pointerdown');
  p.mouse('pointermove', 9, 0);
  p.mouse('pointercancel');
  await settled();
  assert.deepEqual(p.asked, [
    { action: 'move', dx: 7, dy: -2 }, click('hold'), { action: 'move', dx: 9, dy: 0 }, click('release'),
  ]);
});

test('a button is let go when the mouse is given back', async () => {
  const p = open();
  p.ctx.document.pointerLockElement = p.pad;
  p.ctx.document.pointerlockchange();
  p.mouse('pointerdown');
  p.mouse('pointermove', 9, 0);
  p.ctx.document.pointerLockElement = null;
  p.ctx.document.pointerlockchange();
  await settled();
  assert.deepEqual(p.asked.splice(0), [click('hold'), { action: 'move', dx: 9, dy: 0 }, click('release')]);

  p.ctx.document.pointerLockElement = p.pad;
  p.mouse('pointerdown');
  p.ctx.document.pointerLockElement = null;
  p.ctx.document.pointerlockchange();
  p.timers.at(-1).f();
  await settled();
  assert.deepEqual(p.asked, [], 'nothing holds later either');
});

test('a button is let go also when something did not arrive', async () => {
  const p = open({ fails: 'too much at once' });
  p.ctx.slow = true;
  p.mouse('pointerdown');
  p.timers.at(-1).f();
  p.mouse('pointermove', 9, 0);
  p.mouse('pointerup', 9, 0);
  for (let i = 0; i < 4; i++) { await settled(); p.held.shift()?.(); }
  assert.deepEqual(p.asked, [click('hold'), click('release')]);
  assert.match(p.element('control-status').textContent, /too much at once/);
});

test('nothing overtakes, and moves that wait become one', async () => {
  const p = open();
  p.ctx.slow = true;
  p.mouse('pointerdown');
  for (const x of [1, 3, 6]) p.mouse('pointermove', x, 0);
  p.ctx.pressThere('PageDown');
  p.ctx.pressThere('PageDown');
  for (let i = 0; i < 4; i++) { await settled(); assert.equal(p.asked.length, i + 1); p.held.shift()(); }
  assert.deepEqual(p.asked, [
    { action: 'move', dx: 1, dy: 0 }, { action: 'move', dx: 5, dy: 0 }, typed('', 9), typed('', 9),
  ]);
});

test('scrolling down is down on a phone and on a computer', async () => {
  const phone = open();
  await phone.ctx.loadControl();
  phone.wheel(100);
  phone.wheel(3, 1);
  const desk = open({ device: { device_type: 'desktop' } });
  await desk.ctx.loadControl();
  for (const delta of [40, 40, 120, -60]) desk.wheel(delta);
  await settled();
  assert.deepEqual(phone.asked.map((a) => a.dy), [200, 240]);
  assert.deepEqual(desk.asked.map((a) => a.dy), [-120, -120, 120]);
});

test('it is said when the keyboard there is not ready, or nothing arrives', async () => {
  const p = open({ ready: false, fails: 'Device is not connected' });
  await p.ctx.loadControl();
  assert.match(p.element('keyboard-hint').textContent, /not ready/);
  p.ctx.showKeyboardReady(true);
  assert.match(p.element('keyboard-hint').textContent, /^Tab goes there/);
  p.ctx.pressThere('F5');
  p.ctx.pressThere('Escape');
  await settled();
  assert.equal(p.asked.length, 1, 'what waited is not sent late');
  assert.match(p.element('control-status').textContent, /not connected/);
  p.ctx.pressThere('Home');
  await settled();
  assert.equal(p.asked.length, 2);
});

// ---- Chinese review: the slide buttons say they are for slides

test('the slide buttons say "Previous slide" and "Next slide"; a player keeps "Previous" and "Next"', () => {
  assert.match(page, /onclick="pressThere\('PageUp'\)">Previous slide<\/button>/);
  assert.match(page, /onclick="pressThere\('PageDown'\)">Next slide<\/button>/);
  const w = world();
  w.run('playerCard');
  const card = w.ctx.playerCard('vlc');
  assert.equal(card.previous.textContent, '⏮ Previous');
  assert.equal(card.next.textContent, '⏭ Next');
});
