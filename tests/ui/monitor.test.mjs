// Using another computer as a monitor, run against the functions in the
// shipped page. `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Extra monitor ---');
const section = page.slice(start, page.indexOf('// --- This computer ---', start));

const laptop = {
  id: 'a', state: 'connected', pair_state: 'paired',
  incoming_capabilities: ['kdeconnect.virtualmonitor', 'kdeconnect.virtualmonitor.request'],
};

function open(answer) {
  const button = { style: {}, textContent: '' };
  const status = { textContent: '' };
  const seen = { asked: [] };
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'a',
    fetchAPI: async (method, path) => {
      seen.asked.push(`${method} ${path}`);
      return { data: await answer(method) };
    },
    document: { getElementById: (id) => (id === 'core-status' ? status : button) },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  return { ctx, button, status, seen, isMonitor: () => vm.runInContext('isMonitor', ctx) };
}

test('the button starts it, and then stops it', async () => {
  const p = open(() => ({ active: false }));
  await p.ctx.offerMonitor(laptop);
  assert.equal(p.button.style.display, '');
  assert.match(p.button.textContent, /^Use/);
  await p.ctx.useAsMonitor(!p.isMonitor());
  p.ctx.showMonitor(true);
  assert.match(p.button.textContent, /^Stop/);
  await p.ctx.useAsMonitor(!p.isMonitor());
  const path = '/devices/a/virtualmonitor';
  assert.deepEqual(p.seen.asked, [`GET ${path}`, `POST ${path}`, `DELETE ${path}`]);
});

test('one that is a monitor already can be stopped', async () => {
  const p = open(() => ({ active: true }));
  await p.ctx.offerMonitor(laptop);
  assert.match(p.button.textContent, /^Stop/);
});

test('a phone, one that is away and one that is not paired have no button', async () => {
  const p = open(() => assert.fail('asked'));
  for (const not of [{ incoming_capabilities: ['kdeconnect.ping'] }, { state: 'disconnected' }, { pair_state: 'none' }]) {
    await p.ctx.offerMonitor({ ...laptop, ...not });
    assert.equal(p.button.style.display, 'none');
  }
});

test('an answer that comes too late changes nothing', async () => {
  const other = open(() => { other.ctx.currentDeviceId = 'b'; return { active: true }; });
  await other.ctx.offerMonitor(laptop);
  assert.match(other.button.textContent, /^Use/, 'of a device that is not shown any more');
  const told = open(() => { told.ctx.showMonitor(false); return { active: true }; });
  await told.ctx.offerMonitor(laptop);
  assert.match(told.button.textContent, /^Use/, 'older than the event');
});

test('what it lacks is said', async () => {
  const p = open(() => { throw new Error('This computer needs KRDP'); });
  await p.ctx.useAsMonitor(true);
  assert.equal(p.status.textContent, 'This computer needs KRDP');
});
