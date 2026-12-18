// The page's colours: tokens that pass contrast, and nothing outside them.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { world } from './world.mjs';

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
  const bare = css.replace(/\/\*[\s\S]*?\*\//g, '');
  let sheet = bare;
  if (media) {
    const start = bare.indexOf(`@media ${media} {`);
    assert.ok(start >= 0, media);
    let depth = 0, i = bare.indexOf('{', start);
    for (; i < bare.length; i++) {
      if (bare[i] === '{') depth++;
      else if (bare[i] === '}' && --depth === 0) break;
    }
    sheet = bare.slice(bare.indexOf('{', start) + 1, i);
  } else {
    sheet = bare.replace(/@media[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, '');
  }
  const out = {};
  for (const [, selectors, body] of sheet.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!selectors.split(',').map((s) => s.trim().replace(/\s+/g, ' ')).includes(selector)) continue;
    for (const [, prop, value] of body.matchAll(/([\w-]+)\s*:\s*([^;]+)/g)) out[prop] = value.trim();
  }
  return out;
}

const narrow = (selector) => declared(selector, '(max-width: 800px)');

test('a section heading in a pane or in a feature\'s options has room below it', () => {
  const room = (selector) => parseFloat(declared(selector)['margin-bottom'] ?? '0');
  assert.ok(room('.tab-pane > h4') > 0, 'in a pane');
  assert.ok(room('.feature-options > h4') > 0, 'in a feature\'s options');
  // The headings named are such headings.
  assert.match(markup, /id="pane-files"[^>]*>\s*<h3>Files<\/h3>\s*<h4>Send files to the device<\/h4>/);
  assert.match(markup, /<fieldset class="feature-options">\s*<h4>Folder for received files<\/h4>/);
});

test('the pairing request\'s heading keeps its own spacing', () => {
  // It sits in .sas, so neither heading rule above reaches it.
  assert.match(markup, /<div id="sas-display" class="sas"[^>]*>\s*<h4>Pairing Request Pending<\/h4>/);
  assert.equal(declared('.sas h4').margin, '0 0 0.5rem');
});

test('on a narrow screen a device row is one line: its name and state', () => {
  assert.equal(narrow('.device-item').display, 'flex');
  assert.equal(narrow('.device-item')['flex-wrap'], 'wrap');
  assert.equal(narrow('.device-item .device-id').display, 'none');
  assert.equal(narrow('.device-item .badge.type').display, 'none');
  // A pairing's key still shows, on a line of its own.
  assert.equal(narrow('.device-item .pair-key')['flex-basis'], '100%');
});

test('on a narrow screen the ID of a device whose name is not alone in the list shows', () => {
  assert.equal(narrow('.device-item.same-name .device-id').display, 'block');
});

test('the selected device\'s type shows at every width: only the list hides it', () => {
  const bare = css.replace(/\/\*[\s\S]*?\*\//g, '');
  for (const [, selectors, body] of bare.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!/display:\s*none/.test(body)) continue;
    for (const selector of selectors.split(',').map((s) => s.trim())) {
      if (/badge|selected-device/.test(selector)) assert.match(selector, /^\.device-item /, selector);
    }
  }
});

test('on a narrow screen a feature\'s description is a full line under its title', () => {
  assert.equal(narrow('.feature-about')['flex-basis'], '100%');
  // The wide layout keeps it beside the title.
  assert.equal(declared('.feature-about')['text-align'], 'end');
});

// ---- Chinese review, round 3

test('the touchpad says its two sentences as one centred block, the second under the first', () => {
  const pad = declared('.touchpad');
  assert.equal(pad.display, 'flex');
  assert.equal(pad['flex-direction'], 'column');
  assert.equal(pad['text-align'], 'center');
  assert.match(markup, /<div id="touchpad" class="touchpad">Drag here to move its pointer\. Click, hold and scroll as usual\. <span>By keyboard, use the buttons below\.<\/span><\/div>/);
});

test('the help line under the mouse buttons has the room other help lines under controls have', () => {
  assert.match(markup, /<p id="pointer-hint" class="hint mt-sm"><\/p>/);
  assert.match(markup, /<p id="clipboard-result" role="status" class="hint mt-sm">/);
});

test('fields and buttons use the page\'s font; the log keeps monospace', () => {
  for (const tag of ['input', 'select', 'textarea', 'button']) assert.equal(declared(tag)['font-family'], 'inherit', tag);
  assert.equal(declared('.log-box')['font-family'], 'monospace');
});

test('on a narrow screen what the sidebar has after the device list sits after the device\'s pane', () => {
  assert.match(markup, /<div id="device-list">Loading\.\.\.<\/div>\s*(?:<!--[^>]*-->\s*)?<div id="sidebar-more">\s*<details id="computer"/);
  assert.match(markup, /Free software, GPL 2 or later\.[^<]*<\/p>\s*<\/details>\s*<\/div>\s*<\/div>\s*<div class="main">/);
  // Its own top margin would double the gap its border already makes.
  assert.equal(narrow('.layout > #sidebar-more > :first-child')['margin-top'], '0');
});

test('on a wide screen the content column is centred in the main pane', () => {
  assert.equal(declared('.content')['margin-inline'], 'auto');
});

// ---- Panel 3: the event log's entries are evened out, and only those

// The margin after an element's time, as the style sheet's rules that set it
// on a `.log-time` would give it: descendant selectors of ids and classes.
function marginAfter(el) {
  const compound = (part) => ({ id: part.match(/#([\w-]+)/)?.[1], classes: [...part.matchAll(/\.([\w-]+)/g)].map((m) => m[1]) });
  const fits = (node, { id, classes }) => (!id || node.id === id) && classes.every((c) => String(node.className ?? '').split(' ').includes(c));
  const matches = (selector) => {
    const parts = selector.trim().split(/\s+/).map(compound);
    if (!fits(el, parts.at(-1))) return false;
    let node = el.parent;
    for (let i = parts.length - 2; i >= 0; i--) {
      while (node && !fits(node, parts[i])) node = node.parent;
      if (!node) return false;
      node = node.parent;
    }
    return true;
  };
  const bare = css.replace(/\/\*[\s\S]*?\*\//g, '').replace(/@media[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, '');
  let best = { weight: -1, value: undefined };
  for (const [, selectors, body] of bare.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const value = body.match(/margin-inline-end:\s*([^;]+)/)?.[1].trim();
    if (value === undefined) continue;
    for (const selector of selectors.split(',')) {
      if (!/\.log-time\b/.test(selector) || !matches(selector)) continue;
      const weight = (selector.match(/#/g) || []).length * 100 + (selector.match(/\./g) || []).length;
      if (weight >= best.weight) best = { weight, value };
    }
  }
  return best.value;
}

test('a notification row and a call row keep the gap after their time; the event log has one space', () => {
  const w = world({ knownDevices: [], replyDrafts: new Map(), icons: new Map(), formatTime: (t) => t, console: { log() {}, warn() {} } });
  w.doc.createTextNode = (text) => text;
  w.run('notificationRow', 'noteKey', 'renderPluginData', 'logEvent');
  w.ctx.callFields = () => ({ icon: '☎', tone: 'muted', label: 'Ringing', name: 'Ann', number: '1', time: '10:00' });
  const element = (id) => Object.assign(w.doc.getElementById(id), { id });
  element('notifications-list').append(w.ctx.notificationRow({ deviceId: 'a', id: '1', appName: 'App', title: 't', receivedAt: 'x' }).entry);
  element('telephony-state');
  w.ctx.renderPluginData('telephony', { calls: [{}] });
  element('event-log');
  w.ctx.logEvent('SSE', 'x');
  const timeOf = (id) => w.els[id].children[0].children.find((c) => c.className === 'log-time');
  for (const id of ['notifications-list', 'telephony-state']) {
    assert.ok(parseFloat(marginAfter(timeOf(id))) > 0, id);
  }
  assert.equal(parseFloat(marginAfter(timeOf('event-log'))), 0, 'the space in the text is the gap');
});
