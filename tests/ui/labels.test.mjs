// Every field has a name, and the touchpad says how to click by keyboard.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const markup = page.slice(0, page.indexOf('<script'));
const script = page.slice(page.indexOf('<script'));

test('every field in the markup has a name', () => {
  const unnamed = [];
  for (const m of markup.matchAll(/<(input|textarea|select)\b[^>]*>/g)) {
    const tag = m[0];
    if (/type="hidden"/.test(tag)) continue;
    if (/type="file"/.test(tag) && /\shidden[\s>]/.test(tag)) continue;
    if (/\saria-label="[^"]+"/.test(tag)) continue;
    const id = /\sid="([^"]+)"/.exec(tag)?.[1];
    if (id && markup.includes(`<label for="${id}"`)) continue;
    // Inside a <label>: an open one before it, not yet closed.
    const before = markup.slice(0, m.index);
    if (before.lastIndexOf('<label') > before.lastIndexOf('</label>')) continue;
    unnamed.push(tag);
  }
  assert.deepEqual(unnamed, []);
});

test('every field made by the script has a name', () => {
  const unnamed = [];
  const lines = script.split('\n');
  lines.forEach((line, i) => {
    const m = /(?:(\w+)\s*=\s*)?(?:document\.createElement|make)\('(input|select|textarea)'/.exec(line);
    if (!m) return;
    const variable = m[1];
    const window = lines.slice(i, i + 25).join('\n');
    const named = /ariaLabel/.test(line) || /aria-label/.test(line)
      || (variable && (new RegExp(`${variable}\\.ariaLabel`).test(window)
        || new RegExp(`${variable}\\.setAttribute\\('aria-label'`).test(window)
        || new RegExp(`label\\.append\\([^)]*\\b${variable}\\b`).test(window)));
    if (!named) unnamed.push(line.trim());
  });
  assert.deepEqual(unnamed, []);
});

test('the touchpad says how to click by keyboard', () => {
  const pad = /<div id="touchpad"[^>]*>(.*?)<\/div>/.exec(markup)[1].replace(/<[^>]+>/g, '');
  assert.match(pad, /By keyboard, use the buttons below\./);
});
