const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const cut = (from, to) => {
  const start = html.indexOf(from);
  assert.ok(start >= 0, `missing start marker: ${from}`);
  const end = html.indexOf(to, start);
  assert.ok(end > start, `missing end marker: ${to}`);
  return html.slice(start, end);
};

function makeHarness({ url = 'neura://newtab', glass = true, settingsOpen = false } = {}) {
  const h = {
    url,
    tab: 't1',
    glass,
    settingsOpen,
    now: 1000,
    captures: 0,
    timers: [],
    bgCss: '',
  };
  const api = new Function('h', 'setTimeout', 'clearTimeout', `
    const state = {
      get active_tab_id() { return h.tab; },
      get active_url() { return h.url; },
    };
    const Date = { now: () => h.now };
    const window = { _lastNavLoading: false };
    const document = {
      getElementById(id) {
        if (id === 'settings-overlay') return { classList: { contains: (c) => c === 'open' && h.settingsOpen } };
        if (id === 'app') return { classList: { contains: () => false } };
        if (id === 'newtab-placeholder') return { style: { setProperty: (_k, v) => { h.bgCss = v; } } };
        if (id === 'popup-blur-stage') return { classList: { remove() {}, add() {} }, style: {}, innerHTML: '' };
        return null;
      },
    };
    let newtabBgCss = '';
    let _frostShotUrl = null;
    const sidebarInPicture = () => false;
    const takeSidebarFrostShot = () => {};
    const syncPopupBlurStage = () => {};
    const send = (cmd) => { if (cmd === 'CaptureBlurBackdrop') h.captures++; };
    const shouldUsePopupContentBlur = () => h.glass && !h.settingsOpen;

    ${cut('function dropPopupBlur(owner)', 'function isChromeRenderedPage()')}
    ${cut('function isChromeRenderedPage()', 'function shouldUsePopupContentBlur()')}
    ${cut('function sendBlurCapture(tabKey)', '// ── Floating sidebar frost ──')}
    ${cut('function preCapturePopupBlur(urgent', 'function requestPopupContentBlur(force)')}
    ${cut('function clearAllPopupBlur(keepRects)', 'const GLASS_PRECAPTURE_SELECTOR')}
    ${cut('function setNewtabBg(css)', 'const NT_NATURE_PHOTOS')}
    const neura = {${cut('  setContentBlur(dataUrl', '  clearContentBlur()')}};

    return {
      preCapture: preCapturePopupBlur,
      schedule: scheduleChromeBlurPreWarm,
      invalidate: invalidateChromeBlur,
      dropBlur: dropPopupBlur,
      clearAll: clearAllPopupBlur,
      setNewtabBg,
      setContentBlur: (...a) => neura.setContentBlur(...a),
      openPopup: (owner = 'more-menu') => _popupBlurRects.set(owner, { x: 0, y: 0, width: 100, height: 100 }),
      inFlight: () => _popupBlurInFlight,
      dataUrl: () => _popupBlurDataUrl,
    };
  `)(
    h,
    (f, ms = 0) => {
      const t = { f, at: h.now + ms, id: Math.random() };
      h.timers.push(t);
      return t;
    },
    (t) => {
      h.timers = h.timers.filter((x) => x !== t);
    },
  );
  h.advance = (ms) => {
    const end = h.now + ms;
    for (;;) {
      const next = h.timers.filter((t) => t.at <= end).sort((a, b) => a.at - b.at)[0];
      if (!next) break;
      h.timers = h.timers.filter((x) => x !== next);
      h.now = Math.max(h.now, next.at);
      next.f();
    }
    h.now = end;
  };
  return Object.assign(h, api);
}

test('cached chrome page skips redundant PNG capture on toolbar hover and click', () => {
  const h = makeHarness();
  h.schedule(180);
  h.advance(180);
  assert.equal(h.captures, 1);
  h.setContentBlur('data:image/png;base64,FRAME1', true, false);

  // Even 60s later, hover/click on toolbar must reuse the cached chrome backdrop.
  h.advance(60_000);
  h.preCapture(false);
  h.preCapture(true);
  assert.equal(h.captures, 1);
});

test('scroll/resize during an in-flight chrome capture schedules a follow-up capture when it settles', () => {
  const h = makeHarness();
  h.schedule(180);
  h.advance(180);
  assert.equal(h.captures, 1);
  assert.equal(h.inFlight(), true);

  // User scrolls New Tab while capture #1 (~600ms PNG) is still in flight.
  h.advance(100);
  h.schedule(160, true);
  h.advance(160);
  assert.equal(h.captures, 1, 'must not overlap an in-flight capture');

  // Capture #1 finishes; dirty generation mismatch schedules a clean refresh.
  h.setContentBlur('data:image/png;base64,PRE_SCROLL', true, false);
  h.advance(120);
  assert.equal(h.captures, 2, 'must refresh after in-flight capture settles');

  // Capture #2 settles cleanly with no extra retry.
  h.setContentBlur('data:image/png;base64,POST_SCROLL', true, false);
  h.advance(1000);
  assert.equal(h.captures, 2);
});

test('resize while a popup is open marks chrome blur dirty and refreshes once the popup closes', () => {
  const h = makeHarness();
  h.schedule(180);
  h.advance(180);
  h.setContentBlur('data:image/png;base64,INITIAL', true, false);
  assert.equal(h.captures, 1);

  h.openPopup('downloads');
  h.schedule(220, true);
  h.advance(500);
  assert.equal(h.captures, 1, 'must not capture chrome while popup is visible');

  h.dropBlur('downloads');
  h.advance(120);
  assert.equal(h.captures, 2, 'must refresh once last popup closes');
});

test('non-forced scheduleChromeBlurPreWarm cannot downgrade a pending forced refresh', () => {
  const h = makeHarness();
  h.schedule(180);
  h.advance(180);
  h.setContentBlur('data:image/png;base64,INITIAL', true, false);
  assert.equal(h.captures, 1);

  // Scroll requests a forced refresh at +160ms; a non-forced prewarm at +50ms resets the timer.
  h.schedule(160, true);
  h.advance(50);
  h.schedule(180, false);
  h.advance(200);
  assert.equal(h.captures, 2, 'dirty generation must survive non-forced timer reset');
});

test('setNewtabBg remote wallpaper load invalidates and refreshes cached chrome blur', () => {
  const h = makeHarness();
  h.schedule(180);
  h.advance(180);
  h.setContentBlur('data:image/png;base64,BLANK_NEWTAB', true, false);
  assert.equal(h.captures, 1);

  // Remote wallpaper finishes decoding later.
  h.setNewtabBg('url("https://images.unsplash.com/photo-test")');
  h.advance(180);
  assert.equal(h.captures, 2);

  // Same wallpaper applied again is a no-op.
  h.setContentBlur('data:image/png;base64,WITH_WALLPAPER', true, false);
  h.setNewtabBg('url("https://images.unsplash.com/photo-test")');
  h.advance(500);
  assert.equal(h.captures, 2);
});

test('normal websites still refresh stale blur cache on hover after TTL', () => {
  const h = makeHarness({ url: 'https://chatgpt.com/' });
  h.preCapture(false);
  assert.equal(h.captures, 1);
  h.setContentBlur('data:image/jpeg;base64,SITE1', false, false);

  h.advance(500);
  h.preCapture(false);
  assert.equal(h.captures, 1, 'within 1200ms hover TTL');

  h.advance(1000);
  h.preCapture(false);
  assert.equal(h.captures, 2, 'stale website cache refreshes on hover');
});
