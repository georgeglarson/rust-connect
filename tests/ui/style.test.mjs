// The page's colours: tokens that pass contrast, and nothing outside them.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const css = page.match(/<style>([\s\S]*?)<\/style>/)[1];
const cssText = css;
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
  assert.deepEqual(outside.match(/rgba?\(/gi) || [], []);
});

test('focus is visible', () => {
  assert.match(css, /:focus-visible\s*\{[^}]*outline:[^;}]*var\(--focus\)/);
});

// The page without its style sheet, split into what is shown and what runs.
const afterCss = page.slice(page.indexOf('</style>'));
const markup = afterCss.slice(0, afterCss.indexOf('<script'));
const script = afterCss.slice(afterCss.indexOf('const API_BASE'), afterCss.lastIndexOf('</script>'));
const tags = (html) => [...html.matchAll(/<[a-z][^<>]*>/g)].map((m) => m[0]);
const classesOf = (tag) => (tag.match(/\sclass="([^"]*)"/) || [, ''])[1].split(/\s+/).filter(Boolean);

test('inline styles only hide things', () => {
  const written = [...afterCss.matchAll(/\bstyle="([^"]*)"/g)].map((m) => m[1]);
  assert.ok(written.length > 0);
  for (const style of written) assert.match(style, /^display:\s*none;?\s*$/, `inline style: ${style}`);
  const scripted = script.match(/\.style\b(?!\.display\b)(?!\.setProperty\('--)|\bstyle\s*:|cssText/g) || [];
  assert.deepEqual(scripted, []);
});

test('red means removal', () => {
  const red = tags(markup).filter((tag) => classesOf(tag).includes('danger'));
  assert.equal(red.length, 1);
  assert.match(red[0], /id="unpair-device"/);
  for (const handler of ['found()', 'cancelPairing()']) {
    const button = tags(markup).find((tag) => tag.includes(`onclick="${handler}"`));
    assert.ok(button, handler);
    assert.ok(!classesOf(button).includes('danger'), `${handler} is not a removal`);
  }
  // In the script: the Remove of an offered command and the Remove of an address.
  assert.equal(script.match(/danger/g).length, 2);
  assert.match(script, /button\(tr\('Remove'\), \(b\) => saveCommand\(key, null, \[\], b\), 'danger'\)/);
  assert.match(script, /remove\.className = 'danger';\s*remove\.textContent = tr\('Remove'\)/);
});

test('the slides buttons look alike', () => {
  const slides = tags(markup).filter((tag) => tag.includes('onclick="pressThere('));
  assert.equal(slides.length, 4);
  assert.equal(new Set(slides.map((tag) => classesOf(tag).join(' '))).size, 1);
});

test('lists are not logs', () => {
  const byId = (id) => tags(markup).find((tag) => tag.includes(`id="${id}"`));
  for (const id of ['notifications-list', 'telephony-state', 'mpris-players']) {
    assert.ok(classesOf(byId(id)).includes('list'), `${id} is a list`);
    assert.ok(!classesOf(byId(id)).includes('log-box'), `${id} is not a log`);
  }
  assert.ok(classesOf(byId('event-log')).includes('log-box'));
});

test('the Device tab has its buttons in three groups', () => {
  const pane = markup.slice(markup.indexOf('id="pane-core"'), markup.indexOf('id="pane-notifications"'));
  const groups = [...pane.matchAll(/<div class="btn-row">([\s\S]*?)<\/div>/g)]
    .map((m) => [...m[1].matchAll(/id="([\w-]+)"/g)].map((id) => id[1]));
  assert.deepEqual(groups, [
    ['pair-button', 'pair-cancel', 'connect-device', 'disconnect-device'],
    ['ping-device', 'ring-device', 'lock-device', 'use-as-monitor'],
    ['unpair-device'],
  ]);
});

test('Send on the Clipboard tab is the main action', () => {
  const send = tags(markup).find((tag) => tag.includes('onclick="setClipboard()"'));
  assert.ok(send);
  assert.ok(!classesOf(send).includes('secondary'));
});

test('the main pane sits in a capped .content, the sidebar outside it', () => {
  assert.match(css, /\.content\s*\{[^}]*max-width:\s*60rem/);
  const main = markup.slice(markup.indexOf('<div class="main">'));
  assert.match(main, /^<div class="main">\s*<div class="content">/);
  const content = main.indexOf('<div class="content">');
  for (const id of ['no-device-selected', 'device-details', 'plugin-tabs', 'tab-content']) {
    assert.ok(main.indexOf(`id="${id}"`) > content, `${id} is inside .content`);
  }
  assert.ok(markup.indexOf('class="sidebar"') < markup.indexOf('<div class="main">'));
  assert.ok(!markup.slice(0, markup.indexOf('<div class="main">')).includes('class="content"'));
});

test('the focus ring shows on the yellow banner', () => {
  assert.match(css, /\.ringing :focus-visible\s*\{\s*outline-color:\s*var\(--on-accent\)/);
});

test('a feature card wraps instead of overflowing', () => {
  assert.match(css, /\.feature-head\s*\{[^}]*flex-wrap:\s*wrap/);
  assert.match(css, /\.feature-title\s*\{[^}]*max-width:\s*100%/);
  assert.doesNotMatch(css, /\.feature-title\s*\{[^}]*white-space:\s*nowrap/);
});

test('a failed line on the yellow banner is dark on yellow', () => {
  assert.match(css, /\.ringing \[role="status"\]\.error\s*\{\s*color:\s*var\(--on-accent\)/);
  assert.ok(ratio(t('on-accent'), t('warn')) >= 4.5, 'on-accent on warn');
});

test('the list of players is not capped in height', () => {
  assert.match(css, /\.list\.grow\s*\{\s*max-height:\s*none/);
  assert.match(markup, /<div id="mpris-players" class="list grow">/);
});

test('a card heading marked flush loses the card heading margin', () => {
  assert.match(css, /\.card \.flush\s*\{\s*margin:\s*0/);
});

test('the type badge has no border, and a reply field has a top margin', () => {
  assert.match(css, /\.badge\.type\s*\{[^}]*border:\s*0/);
  assert.match(css, /\.note-reply\s*\{\s*margin-top:\s*0\.3rem/);
});

test('options of a feature that is off keep their contrast', () => {
  // A person can use them, so nothing about the switch being off fades them.
  // Each innermost rule, also those inside @media.
  for (const [, selector, body] of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!/feature|read-lock|fieldset/.test(selector)) continue;
    assert.doesNotMatch(body, /opacity|filter/, selector.trim());
  }
});

// ---- Chinese review: spacing and the narrow layout

// The declarations a selector gets from the rules at the top level of the
// style sheet, or from those inside the @media block named.
function declared(selector, media) {
  const css = cssText.replace(/\/\*[\s\S]*?\*\//g, '');
  let sheet = css;
  if (media) {
    const start = css.indexOf(`@media ${media} {`);
    assert.ok(start >= 0, media);
    let depth = 0, i = css.indexOf('{', start);
    for (; i < css.length; i++) {
      if (css[i] === '{') depth++;
      else if (css[i] === '}' && --depth === 0) break;
    }
    sheet = css.slice(css.indexOf('{', start) + 1, i);
  } else {
    sheet = css.replace(/@media[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, '');
  }
  const out = {};
  for (const [, selectors, body] of sheet.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!selectors.split(',').map((s) => s.trim().replace(/\s+/g, ' ')).includes(selector)) continue;
    for (const [, prop, value] of body.matchAll(/([\w-]+)\s*:\s*([^;]+)/g)) out[prop] = value.trim();
  }
  return out;
}

test('a section heading in a pane or in a feature\'s options has room below it', () => {
  assert.equal(declared('.tab-pane > h4')['margin-bottom'], '0.4rem');
  assert.equal(declared('.feature-options > h4')['margin-bottom'], '0.4rem');
  // The headings named are such headings.
  assert.match(markup, /id="pane-files"[^>]*>\s*<h3>Files<\/h3>\s*<h4>Send files to the device<\/h4>/);
  assert.match(markup, /<fieldset class="feature-options">\s*<h4>Folder for received files<\/h4>/);
});

test('on a narrow screen a device row is one line: its name and state', () => {
  const narrow = (selector) => declared(selector, '(max-width: 800px)');
  assert.equal(narrow('.device-item').display, 'flex');
  assert.equal(narrow('.device-item')['flex-wrap'], 'wrap');
  assert.equal(narrow('.device-item')['align-items'], 'center');
  assert.equal(narrow('.device-item h3').margin, '0');
  assert.equal(narrow('.device-item h3').flex, '1');
  assert.equal(narrow('.device-item .device-id').display, 'none');
  assert.equal(narrow('.device-item .badge.type').display, 'none');
  // A pairing's key still shows, on a line of its own.
  assert.equal(narrow('.device-item .pair-key')['flex-basis'], '100%');
  // The ID line is the one the page marks.
  assert.match(page, /idMeta\.className = 'meta device-id';/);
});

test('on a narrow screen a feature\'s description is a full line under its title', () => {
  const about = declared('.feature-about', '(max-width: 800px)');
  assert.equal(about['flex-basis'], '100%');
  assert.equal(about['text-align'], 'start');
  // Close under the title, not a whole gap away.
  assert.equal(declared('.feature-head', '(max-width: 800px)')['row-gap'], '0.4rem');
  // The wide layout keeps it beside the title.
  assert.equal(declared('.feature-about')['text-align'], 'end');
});

// ---- Chinese review, round 3

test('the touchpad says its two sentences as one centred block, the second under the first', () => {
  const pad = declared('.touchpad');
  assert.equal(pad.display, 'flex');
  assert.equal(pad['flex-direction'], 'column');
  assert.equal(pad['align-items'], 'center');
  assert.equal(pad['text-align'], 'center');
  // At every width: no narrow rule lays it out otherwise.
  assert.deepEqual(declared('.touchpad', '(max-width: 800px)'), {});
  assert.match(markup, /<div id="touchpad" class="touchpad">Drag here to move its pointer\. Click, hold and scroll as usual\. <span>By keyboard, use the buttons below\.<\/span><\/div>/);
});

test('the help line under the mouse buttons has the room other help lines under controls have', () => {
  assert.match(markup, /<p id="pointer-hint" class="hint mt-sm"><\/p>/);
  assert.match(markup, /<p id="clipboard-result" role="status" class="hint mt-sm">/);
});

test('text fields use the page\'s font; the log keeps monospace', () => {
  for (const field of ['input', 'select', 'textarea']) assert.equal(declared(field)['font-family'], 'inherit', field);
  assert.equal(declared('.log-box')['font-family'], 'monospace');
});

test('on a narrow screen what the sidebar has after the device list sits after the device\'s pane', () => {
  assert.match(markup, /<div id="device-list">Loading\.\.\.<\/div>\s*(?:<!--[^>]*-->\s*)?<div id="sidebar-more">\s*<details id="computer"/);
  assert.match(markup, /Free software, GPL 2 or later\.[^<]*<\/p>\s*<\/details>\s*<\/div>\s*<\/div>\s*<div class="main">/);
  const after = declared('.layout > #sidebar-more', '(max-width: 800px)');
  assert.equal(after.padding, '1rem');
  assert.equal(after['border-top'], '1px solid var(--border)');
});

test('on a wide screen the content column is centred in the main pane, at its own width', () => {
  const content = declared('.content');
  assert.equal(content['max-width'], '60rem');
  assert.equal(content['margin-inline'], 'auto');
  assert.deepEqual(declared('.content', '(max-width: 800px)'), {});
});
