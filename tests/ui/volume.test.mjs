// The outputs of another computer, run against the functions in the shipped
// page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Volume ---');
const section = page.slice(start, page.indexOf('// --- SSE & Event Log ---', start));

const speakers = { name: 'alsa.1', description: 'Speakers', volume: 32768, maxVolume: 65536, muted: false, enabled: true };

function open() {
  const node = (tag) => {
    const el = { tag, style: {}, children: [], textContent: '' };
    el.append = (...c) => el.children.push(...c);
    el.replaceChildren = (...c) => { el.children = c; el.filled = (el.filled ?? 0) + 1; };
    return el;
  };
  const pane = node('div');
  const asked = [];
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'd',
    fetchAPI: async (method, path, body) => { asked.push(JSON.parse(JSON.stringify([method, path, body]))); },
    logEvent() {},
    document: { getElementById: () => pane, createElement: node },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  const all = (el) => [el, ...el.children.flatMap(all)];
  const input = (type, i = 0) => all(pane.children[i]).find((e) => e.type === type);
  const texts = () => all(pane).map((e) => e.textContent).filter(Boolean);
  return { ctx, pane, asked, input, texts, show: (...outputs) => ctx.showOutputs(outputs) };
}

test('each output is shown as it is, and changed by its name', () => {
  const p = open();
  p.show(speakers, { name: 'hdmi', volume: 0, maxVolume: 100, muted: true });
  assert.deepEqual(p.texts(), ['Speakers', '50%', ' Muted', 'hdmi', '0%', ' Muted']);
  assert.ok(p.input('radio').checked && !p.input('radio', 1).checked);
  assert.ok(!p.input('checkbox').checked && p.input('checkbox', 1).checked);
  assert.equal(p.input('range', 1).max, 100);
  p.input('range').value = '1000';
  p.input('range').onchange();
  p.input('checkbox', 1).checked = false;
  p.input('checkbox', 1).onchange();
  p.input('radio', 1).onchange();
  assert.deepEqual(p.asked, [
    { name: 'alsa.1', volume: 1000 }, { name: 'hdmi', muted: false }, { name: 'hdmi', enabled: true },
  ].map((body) => ['POST', '/devices/d/volume', body]));
});

test('a slider that is held stays where it is', () => {
  const p = open();
  p.show(speakers);
  const slider = p.input('range');
  slider.value = 5;
  slider.oninput();
  p.show({ ...speakers, volume: 60000 });
  assert.equal(slider.value, 5);
  assert.equal(p.pane.filled, 1);
  slider.onchange();
  p.show({ ...speakers, volume: 60000 });
  assert.equal(slider.value, 60000);
});

test('outputs that are gone go, and a phone has none', () => {
  const p = open();
  p.show(speakers, { name: 'hdmi' });
  p.show({ name: 'hdmi' });
  assert.equal(p.pane.children.length, 1);
  const row = p.pane.children[0];
  p.ctx.currentDeviceId = 'e';
  p.show({ name: 'hdmi' });
  assert.notEqual(p.pane.children[0], row);
  p.show();
  assert.match(p.texts()[0], /no outputs/);
});
