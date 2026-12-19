// The start of the page at /docs: it gets the description of the API with
// the key the web page keeps, or asks for it.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const script = readFileSync(new URL('../../src/api/ui/docs.js', import.meta.url), 'utf8');

// What the page does with `kept` as its key, when the daemon takes `right`.
async function open(kept, right = 'right', status = 401, storage = undefined) {
  const store = new Map(kept ? [['rust_connect_api_key', kept]] : []);
  const seen = { shown: [], sent: [], text: '' };
  const part = () => ({
    children: [], listeners: {}, value: '',
    append(...more) { this.children.push(...more); },
    replaceChildren(...more) { this.children = more; },
    addEventListener(name, f) { this.listeners[name] = f; },
    focus() {},
  });
  const root = part();
  const kept_ = {
    getItem: (k) => store.get(k) ?? null,
    setItem: (k, v) => {
      if (storage === 'full') throw new Error('QuotaExceededError');
      store.set(k, v);
    },
  };
  const Bundle = (options) => { seen.shown.push(options); };
  Bundle.presets = {};
  const window = {};
  const ctx = vm.createContext({
    window, URL, SwaggerUIBundle: Bundle, SwaggerUIStandalonePreset: {},
    location: { origin: 'http://localhost:9090', href: 'http://localhost:9090/docs/' },
    get localStorage() {
      if (storage === 'blocked') throw new Error('SecurityError');
      return kept_;
    },
    document: { getElementById: () => root, createElement: part },
    fetch: async (url, { headers }) => {
      assert.equal(url, '/api-docs/openapi.json');
      seen.sent.push(headers['X-API-Key']);
      if (status === 'gone') throw new TypeError('Failed to fetch');
      const ok = headers['X-API-Key'] === right;
      return { ok, status: ok ? 200 : status, json: async () => {
        if (status === 'cut off') throw new TypeError('network error');
        return { openapi: '3.1.0' };
      } };
    },
  });
  vm.runInContext(script, ctx);
  await window.onload();
  const form = () => root.children.find((c) => c.listeners.submit);
  const words = () => root.children.map((c) => c.textContent ?? '').join(' ');
  return { seen, store, form, words };
}

test('with the key of the web page, the description is shown', async () => {
  const { seen, form } = await open('right');
  assert.equal(seen.shown[0].spec.openapi, '3.1.0');
  assert.equal(form(), undefined);
});

test('a request tried on the page has the key, one to elsewhere does not', async () => {
  const { seen } = await open('right');
  const add = seen.shown[0].requestInterceptor;
  assert.equal(add({ url: '/api/v1/devices', headers: {} }).headers['X-API-Key'], 'right');
  assert.equal(add({ url: 'http://localhost:9090/x', headers: {} }).headers['X-API-Key'], 'right');
  assert.equal(add({ url: 'https://example.com/x', headers: {} }).headers['X-API-Key'], undefined);
});

test('without a key, or with a wrong one, it asks and goes on from there', async () => {
  for (const kept of [null, 'wrong']) {
    const { seen, store, form } = await open(kept);
    assert.equal(seen.shown.length, 0);
    const input = form().children.find((c) => c.type === 'password');
    input.value = ' right ';
    await form().listeners.submit({ preventDefault() {} });
    assert.equal(seen.shown.length, 1);
    assert.equal(store.get('rust_connect_api_key'), 'right');
  }
});

test('a wrong key given is not kept', async () => {
  const { store, form, words } = await open(null);
  form().children.find((c) => c.type === 'password').value = 'wrong';
  await form().listeners.submit({ preventDefault() {} });
  assert.equal(store.size, 0);
  assert.match(words(), /not the key/);
});

test('it says so when the daemon does not answer, or not as it should', async () => {
  assert.match((await open('right', 'right', 'gone')).words(), /does not answer/);
  const { words, form } = await open('right', 'other', 429);
  assert.match(words(), /429/);
  assert.equal(form(), undefined);
});

test('the key from "Authorize" is not sent next to ours', async () => {
  const { seen } = await open('right');
  const { headers } = seen.shown[0].requestInterceptor({ url: '/x', headers: { 'x-api-key': 'theirs', accept: 'a' } });
  assert.deepEqual({ ...headers }, { accept: 'a', 'X-API-Key': 'right' });
});

test('where the browser keeps nothing, it asks, and shows the description', async () => {
  for (const storage of ['blocked', 'full']) {
    const { seen, form } = await open(null, 'right', 401, storage);
    form().children.find((c) => c.type === 'password').value = 'right';
    await form().listeners.submit({ preventDefault() {} });
    assert.equal(seen.shown.length, 1, storage);
  }
});

test('an answer that is cut off is said too', async () => {
  const { seen, words } = await open('right', 'right', 'cut off');
  assert.equal(seen.shown.length, 0);
  assert.match(words(), /does not answer/);
});

test('a key can be given once at a time', async () => {
  const { form } = await open(null);
  const button = form().children.find((c) => c.textContent === 'Open');
  const going = form().listeners.submit({ preventDefault() {} });
  assert.equal(button.disabled, true);
  await going;
  assert.ok(!form().children.find((c) => c.textContent === 'Open').disabled);
});
