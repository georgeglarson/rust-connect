// Opening the page signed in, run against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const between = (from, to) => page.slice(page.indexOf(from), page.indexOf(to));

async function signIn(hash, answer) {
  const seen = { asked: [], places: [], stored: {} };
  const ctx = vm.createContext({
    apiKey: 'old', API_BASE: '/api/v1',
    location: { hash, pathname: '/ui/' },
    history: { replaceState: (a, b, to) => seen.places.push(to) },
    localStorage: { setItem: (k, v) => { seen.stored[k] = v; } },
    fetch: async (path, options) => { seen.asked.push([path, options.method, JSON.parse(options.body)]); return answer(); },
  });
  vm.runInContext(between('async function signIn()', 'async function fetchAPI('), ctx);
  await ctx.signIn();
  return { key: ctx.apiKey, ...seen };
}

const given = () => ({ ok: true, json: async () => ({ data: { api_key: 'new' } }) });

test('the code in the address is exchanged for the key and taken out of it', async () => {
  const start = await signIn('#signin=ab12', given);
  assert.equal(start.key, 'new');
  assert.deepEqual(start.stored, { rust_connect_api_key: 'new' });
  assert.deepEqual(start.asked, [['/api/v1/page/sign-in', 'POST', { code: 'ab12' }]]);
  assert.deepEqual(start.places, ['/ui/']);
  const place = await signIn('#write=a/%2B1%26x/&signin=ab12', given);
  assert.deepEqual(place.places, ['/ui/#write=a/%2B1%26x/']);
});

test('without a code, or with one that is no use, the key stays', async () => {
  const none = await signIn('#commands=a', given);
  assert.deepEqual([none.key, none.asked, none.places], ['old', [], []]);
  const used = await signIn('#signin=ab12', () => ({ ok: false }));
  assert.deepEqual([used.key, used.stored, used.places], ['old', {}, ['/ui/']]);
  const gone = await signIn('#signin=ab12', () => { throw new Error('no daemon'); });
  assert.equal(gone.key, 'old');
});
