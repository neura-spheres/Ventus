const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const cut = (from, to) => html.slice(html.indexOf(from), html.indexOf(to, html.indexOf(from)));

// Every function the UI has and this test does not care about.
const quiet = (names) => names.map((name) => `const ${name} = () => {};`).join('\n');

// The auto-hide code with a horizontal tab layout. `sent` is what went to Rust.
function ui() {
  const s = { hover: false, sent: [], layout: 'horizontal', mode: 'auto_hide' };
  const classes = new Set();
  const app = { classList: {
    add: (n) => classes.add(n), remove: (n) => classes.delete(n), contains: (n) => classes.has(n),
    toggle: (n, on) => (on ? classes.add(n) : classes.delete(n)),
  } };
  const bar = { matches: () => s.hover };
  const document = {
    documentElement: { style: { setProperty() {} } },
    getElementById: (id) => ({ app, 'top-chrome': bar })[id] || null,
    querySelector: () => null,
  };
  const api = new Function('s', 'document', 'setTimeout', `
    let sidebarPeeking = false, sidebarPinned = false, sidebarHideTimer = null, sidebarClipTimer = null;
    let _frostSlideEnd = 0, _frostLive = false, _sidebarLeaving = false, _sidebarSolid = false, mediaContentLeft = 0;
    const _popupBlurRects = new Map(), _chromeOverlayCache = {}, GLASS_BLUR_OWNERS = new Set();
    const state = { settings: { get appearance() { return { sidebar_mode: s.mode }; } } };
    const horizontalTabs = () => s.layout === 'horizontal', isChromeRenderedPage = () => false;
    const send = (cmd, d) => s.sent.push(d.visible ? 'open' : 'closed'), sidebarFrostShotFits = () => true;
    ${quiet(['syncSidebarWidth', 'positionMediaDownload', 'positionNativeDialog', 'positionPasswordPopovers',
    'syncPopupBlurStage', 'cancelSidebarHide', 'clearSidebarClipTimer', 'clearSidebarPinTimer', 'scheduleSidebarPin',
    'syncSidebarFrost', 'paintSidebarStill', 'setSidebarLive', 'endSidebarFrost', 'scheduleChromeBlurPreWarm',
    '_syncSidebarBtnState', 'bookmarksBarVisible', 'scheduleBalanceToolbarUrl', 'renderTabLayoutSettings', 'renderBookmarksBar'])}
    ${cut('function markSidebarClosed', '// Normal and Incognito tabs')}
    ${cut('function _doHideSidebar', '// Schedule a close with debounce')}
    ${cut('function hideFloatingSidebar', 'function leftEdgePeek')}
    ${cut('function applySidebarMode', 'function toolbarAction(')}
    const neura = {${cut('  setLayout(sidebarW', '  setWindowMaximized(v)')}};
    return { applySidebarMode, pin: () => { sidebarPeeking = sidebarPinned = true; },
      page: () => neura.setLayout(0, 0, 0, 0, 40, 44, 0, false),
      newTab: () => neura.setLayout(0, 84, 0, 0, 40, 44, 0, false),
      open: () => sidebarPeeking, pinned: () => sidebarPinned };
  `)(s, document, (f) => f());
  return Object.assign(s, api, { has: (n) => classes.has(n) });
}

test('leaving the new tab page hides the bar only if nobody is using it', () => {
  const s = ui();
  s.newTab();
  s.page();
  assert.ok(s.has('bar-auto-hide') && !s.open());

  s.newTab();
  s.hover = true; // the click on a tab that brought the page up
  s.page();
  assert.ok(s.open() && s.has('sidebar-floating-open'));
  assert.deepEqual(s.sent, ['open']);

  s.newTab();
  assert.ok(!s.open() && !s.has('bar-auto-hide'));
  assert.deepEqual(s.sent, ['open', 'closed']);
});

test('a pinned sidebar does not leave the bar stuck when another window changes the tab layout', () => {
  const s = ui();
  s.layout = 'vertical';
  s.applySidebarMode();
  s.pin();
  s.applySidebarMode();
  assert.ok(s.pinned(), 'other settings leave it alone');
  s.layout = 'horizontal';
  s.applySidebarMode();
  assert.ok(!s.open() && !s.pinned());
});

test('"Icons only" is offered for vertical tabs and never shown for the top bar', () => {
  const iconsOnly = {}, els = { 'set-sidebar-mode': { querySelector: () => iconsOnly } };
  const document = { getElementById: (id) => (els[id] ??= { classList: { toggle() {} }, setAttribute() {} }) };
  const show = (horizontal, sidebar_mode) => {
    new Function('document', 'state', 'horizontalTabs', `
      ${cut('function renderTabLayoutSettings', '\n}')}}
      renderTabLayoutSettings();
    `)(document, { settings: { appearance: { sidebar_mode } } }, () => horizontal);
    return [els['set-sidebar-mode'].value, iconsOnly.hidden];
  };
  assert.deepEqual(show(false, 'compact'), ['compact', false]);
  assert.deepEqual(show(true, 'compact'), ['expanded', true]);
  assert.deepEqual(show(true, 'auto_hide'), ['auto_hide', true]);
});
