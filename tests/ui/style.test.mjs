// The page's colours: tokens that pass contrast, and nothing outside them.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const css = page.match(/<style>([\s\S]*?)<\/style>/)[1];
const root = (css.match(/:root\s*\{([^}]*)\}/) || [, ''])[1];
const tokens = Object.fromEntries([...root.matchAll(/--([\w-]+):\s*(#[0-9a-fA-F]{3,6})\s*;/g)].map(([, n, v]) => [n, v]));

// WCAG 2.x relative luminance and contrast ratio.
function luminance(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function ratio(a, b) {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}
const t = (name) => {
  assert.ok(tokens[name], `missing token --${name}`);
  return tokens[name];
};

test('the colour tokens pass AA', () => {
  const cases = [
    [t('muted'), t('surface'), 4.5],
    [t('muted'), t('bg'), 4.5],
    [t('text'), t('field'), 4.5],
    [t('on-danger'), t('danger'), 4.5],
    [t('danger-text'), t('bg'), 4.5],
    [t('danger-text'), t('surface'), 4.5],
    [t('on-accent'), t('accent'), 4.5],
    [t('border'), t('surface'), 3],
    [t('border'), t('field'), 3],
    [t('focus'), t('surface'), 3],
  ];
  for (const [fg, bg, min] of cases) {
    assert.ok(ratio(fg, bg) >= min, `${fg} on ${bg} is ${ratio(fg, bg).toFixed(2)}, needs ${min}`);
  }
});

test('no colour is written outside the tokens', () => {
  const outside = css.replace(/:root\s*\{[^}]*\}/, '');
  assert.deepEqual(outside.match(/#[0-9a-f]{3,6}\b/gi) || [], []);
});

test('focus is visible', () => {
  assert.match(css, /:focus-visible\s*\{[^}]*outline:[^;}]*var\(--focus\)/);
});
