// What plays on a device, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Media ---');
const section = page.slice(start, page.indexOf('// --- Files ---', start));

const song = {
  player: 'Music', title: 'Song', artist: 'Somebody', album: 'Album', isPlaying: true, length: 60000,
  pos: 10000, volume: 40, canPlay: true, canPause: true, canGoNext: true, canSeek: true,
};

function open(picture = async () => 'a picture') {
  const node = (tag) => {
    const el = { tag, style: {}, children: [], textContent: '' };
    el.append = (...c) => { for (const x of c) { x.parentElement = el; el.children.push(x); } };
    el.replaceChildren = (...c) => { el.children = []; el.filled = (el.filled ?? 0) + 1; el.append(...c); };
    return el;
  };
  const pane = node('div');
  const asked = [], pictures = [], let_go = [];
  let tick, now = 0;
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'd',
    fetchAPI: async (method, path, body) => { asked.push(JSON.parse(JSON.stringify([method, path, body]))); },
    fileFrom: (path) => { pictures.push(path); return picture(path); },
    logEvent() {},
    document: { getElementById: () => pane, createElement: node },
    URL: { createObjectURL: () => `blob:${pictures.length}`, revokeObjectURL: (u) => let_go.push(u) },
    Date: { now: () => now },
    setInterval: (f) => { tick = f; },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  const all = (el) => [el, ...el.children.flatMap(all)];
  const find = (what) => all(pane).find(what);
  const button = (text) => find((e) => e.tag === 'button' && e.textContent.includes(text));
  const line = (text) => find((e) => e.tag === 'label' && (e.textContent + e.children.map((c) => c.textContent)).includes(text));
  return {
    ctx, pane, asked, pictures, let_go, find, button, line,
    show: (...players) => ctx.showPlayers(players),
    later: (ms) => { now += ms; tick(); },
    input: (text) => line(text).children.find((c) => c.tag !== 'span'),
  };
}
const settle = () => new Promise((r) => setImmediate(r));

test('each control asks for what it says', () => {
  const p = open();
  p.show({ ...song, player: 'a/b', loopStatus: 'None', shuffle: false });
  p.button('Next').onclick();
  p.button('Pause').onclick();
  for (const [text, value] of [['Position', '30000'], ['Volume', '70'], ['Repeat', 'Track']]) {
    p.input(text).value = value;
    p.input(text).onchange();
  }
  p.input('Shuffle').checked = true;
  p.input('Shuffle').onchange();
  assert.ok(p.asked.every(([method, path]) => method === 'POST' && path === '/devices/d/mpris/a%2Fb/action'));
  assert.deepEqual(p.asked.map((a) => a[2]), [
    { action: 'Next' }, { action: 'PlayPause' }, { position_ms: 30000 }, { volume: 70 }, { loop_status: 'Track' }, { shuffle: true },
  ]);
});

test('only what the player can do is offered', () => {
  const p = open();
  p.show(song);
  const there = (el) => el.style.display !== 'none';
  assert.ok(there(p.line('Position')) && there(p.line('Volume')));
  assert.ok(!there(p.line('Repeat')) && !there(p.line('Shuffle')) && !there(p.button('Forward')));
  assert.ok(p.button('Previous').disabled && !p.button('Next').disabled);
  p.show({ ...song, canSeek: false, canFastForward: true, canPause: false });
  assert.ok(!there(p.line('Position')) && there(p.button('Forward')) && !there(p.button('Back')));
  assert.ok(p.button('Pause').disabled);
  p.show({ ...song, canPause: false, isPlaying: false });
  assert.ok(!p.button('Play').disabled);
  // What a Mac says of a player without one.
  p.show({ ...song, volume: -1 });
  assert.ok(!there(p.line('Volume')));
});

test('the position goes on while it plays, and not past the end', () => {
  const p = open();
  const at = () => p.input('Position').value;
  p.show({ ...song, rate: 2 });
  p.later(5000);
  assert.equal(at(), 20000);
  assert.equal(p.line('Position').children[2].textContent, '0:20 / 1:00');
  p.later(500000);
  assert.equal(at(), 60000);
  p.show({ ...song, isPlaying: false });
  p.later(5000);
  assert.equal(at(), 10000);
});

test('a slider that is held stays, and its card with it', () => {
  const p = open();
  p.show(song);
  const position = p.input('Position');
  position.value = 42000;
  position.oninput();
  p.later(1000);
  p.show({ ...song, title: 'Next song', pos: 0 });
  assert.equal(position.value, 42000);
  assert.equal(p.input('Position'), position);
  assert.equal(p.pane.filled, 1);
  assert.ok(p.find((e) => e.textContent === 'Next song'));
  position.onchange();
  p.later(1000);
  assert.equal(position.value, 1000);
});

test('a player that is gone goes, and so do those of another device', () => {
  const p = open();
  p.show(song, { ...song, player: 'Radio' });
  p.show({ ...song, player: 'Radio' });
  assert.equal(p.pane.children.length, 1);
  const radio = p.pane.children[0];
  p.ctx.currentDeviceId = 'e';
  p.show({ ...song, player: 'Radio' });
  assert.notEqual(p.pane.children[0], radio);
  p.show();
  assert.equal(p.pane.children[0].textContent, 'No media playing');
});

test('the picture is asked for until it is there, and goes with the song', async () => {
  let there = false;
  const p = open(async () => { if (!there) throw new Error('not yet'); return 'a picture'; });
  const withArt = { ...song, albumArtUrl: 'content://1' };
  const art = () => p.find((e) => e.tag === 'img');
  p.show(withArt);
  await settle();
  assert.ok(art().hidden);
  there = true;
  p.show(withArt);
  await settle();
  assert.ok(!art().hidden);
  assert.deepEqual(p.pictures, Array(2).fill('/devices/d/mpris/Music/album-art'));
  p.show(withArt);
  await settle();
  assert.equal(p.pictures.length, 2);
  p.show(song);
  assert.ok(art().hidden);
  assert.deepEqual(p.let_go, ['blob:2']);
});
