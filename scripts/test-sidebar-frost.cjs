const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const cut = (from, to) => html.slice(html.indexOf(from), html.indexOf(to));

const rust = fs.readFileSync(path.join(__dirname, '../src/runtime/scripts.rs'), 'utf8').replace(/\r\n/g, '\n');

// Runs takeSidebarFrostShot with a given page and sidebar state, and reports whether it was kept.
function keeps({ url = 'neura://newtab', shotUrl = url, open = false, live = false, fromChrome = true }) {
  return new Function('o', `
    let _frostShot = null;
    const _frostShotUrl = o.shotUrl, state = { active_url: o.url, active_tab_id: 't1' };
    const _frostLive = o.live, _frostTab = 't1', sidebarPeeking = false;
    const sidebarOnScreen = () => o.open, window = { innerWidth: 800, innerHeight: 600 };
    const getContentViewportRect = () => ({ top: 60, width: 800, height: 540 });
    const document = { getElementById: () => ({ style: {} }) };
    const Image = class { decode() { return Promise.resolve(); } };
    ${cut('function isChromeRenderedPage', 'function shouldUsePopupContentBlur')}
    ${cut('function sidebarInPicture', 'function sidebarFrostShotFits')}
    ${cut('async function takeSidebarFrostShot', 'function preCapturePopupBlur')}
    return takeSidebarFrostShot('data:', o.fromChrome).then(() => !!_frostShot);
  `)({ url, shotUrl, open, live, fromChrome });
}

test('the sidebar keeps only pictures of the current page without itself in them', async () => {
  assert.equal(await keeps({}), true);
  assert.equal(await keeps({ shotUrl: null }), false);
  assert.equal(await keeps({ url: '', shotUrl: null }), false);
  assert.equal(await keeps({ open: true }), false);
  assert.equal(await keeps({ shotUrl: 'https://a.test/' }), false);
  const site = { url: 'https://a.test/', fromChrome: false };
  assert.equal(await keeps(site), true);
  assert.equal(await keeps({ ...site, open: true }), true, 'the sidebar is not part of a website');
  assert.equal(await keeps({ ...site, live: true }), false);
  assert.equal(await keeps({ ...site, fromChrome: true }), false);
});

// The UI's side of the sidebar with a hand-driven clock. `sent` is what went to Rust.
function ui({ url = 'https://a.test/', usable = true, shot = url } = {}) {
  const s = { url, usable, shot, tab: 't1', now: 0, sent: [], timers: [], frames: [] };
  const lists = {};
  s.has = (id, name) => !!lists[id]?.has(name);
  const element = (id) => {
    const set = lists[id] ||= new Set();
    return { classList: {
      add: (n) => set.add(n), remove: (n) => set.delete(n), contains: (n) => set.has(n),
      toggle: (n, on) => (on ? set.add(n) : set.delete(n)),
    } };
  };
  const api = new Function('s', 'document', 'setTimeout', 'clearTimeout', 'requestAnimationFrame', 'performance', `
    let sidebarPeeking = false, sidebarPinned = false, sidebarHideTimer = null, sidebarClipTimer = null, sidebarPinTimer = null;
    let _frostShot = { url: s.shot }, _frostTimer = 0, _frostLive = false, _frostTab = '', _frostSlideEnd = 0;
    let _sidebarLeaving = false, _sidebarSolid = false;
    const SIDEBAR_FROST_PULSE = 500, window = {}, sidebarHideDelay = 100;
    const state = { get active_url() { return s.url; }, get active_tab_id() { return s.tab; } };
    const send = (cmd, d) => s.sent.push(cmd === 'SidebarFrost' ? (d.show ? 'blur' : 'unblur') : d.visible ? (d.pinned ? 'pin' : 'open') : 'closed');
    const horizontalTabs = () => false, effectiveTheme = () => 'dark', _syncSidebarBtnState = () => {};
    const shouldUsePopupContentBlur = () => s.usable, scheduleChromeBlurPreWarm = () => {};
    const preCapturePopupBlur = () => s.sent.push('picture');
    ${cut('function isChromeRenderedPage', 'function shouldUsePopupContentBlur')}
    ${cut('function sidebarFrostShotFits', 'async function takeSidebarFrostShot')}
    ${cut('function cancelSidebarHide', 'function syncSidebarWidth')}
    ${cut('function clearSidebarPinTimer', '// Schedule a close with debounce')}
    ${cut('function hideFloatingSidebar', 'function leftEdgePeek')}
    const window_neura = {${cut('  sidebarFrostReady(ready)', '  setContentBlur(dataUrl')}};
    return { show: showFloatingSidebar, hide: hideFloatingSidebar, enter: cancelSidebarHide,
      sync: syncSidebarFrost, taken: () => { _frostShot = { url: s.url }; syncSidebarFrost(); }, close: markSidebarClosed, ...window_neura };
  `)(s, { getElementById: element },
    (f, ms = 0) => { const t = { f, at: s.now + ms }; s.timers.push(t); return t; },
    (t) => { s.timers = s.timers.filter((x) => x !== t); },
    (f) => s.frames.push(f), { now: () => s.now });
  s.wait = (ms) => {
    const end = s.now + ms;
    for (;;) {
      const t = s.timers.filter((x) => x.at <= end).sort((a, b) => a.at - b.at)[0];
      if (!t) break;
      s.timers = s.timers.filter((x) => x !== t);
      s.now = Math.max(s.now, t.at);
      t.f();
    }
    s.now = end;
  };
  s.paint = (n = 2) => { while (n--) s.frames.splice(0).forEach((f) => f()); };
  s.take = () => s.sent.splice(0);
  s.moving = () => s.has('app', 'sidebar-floating-open');
  s.live = () => s.has('sidebar-still', 'live');
  return Object.assign(s, api);
}

function opened(options) {
  const s = ui(options);
  s.show(false);
  s.wait(220);
  s.sidebarFrostReady(true);
  s.take();
  return s;
}

test('the sidebar slides in with its own picture, and the page blurs itself only after that', () => {
  const s = ui();
  s.show(false);
  assert.ok(s.has('sidebar-still', 'on') && !s.live());
  s.wait(210);
  assert.deepEqual(s.take(), ['open']);
  s.wait(10);
  assert.deepEqual(s.take(), ['blur']);
  assert.ok(!s.live(), 'the picture stays until the page answers');
  s.sidebarFrostReady(false);
  assert.ok(!s.live());
  s.sidebarFrostReady(true);
  assert.ok(s.live());
  s.wait(500);
  assert.deepEqual(s.take(), ['blur']);
});

test('the sidebar slides away only after the blur of the page has gone', () => {
  const s = opened();
  s.hide(true);
  assert.ok(!s.live() && s.moving());
  assert.deepEqual(s.take(), [], 'the picture has to be on screen first');
  s.paint();
  assert.deepEqual(s.take(), ['unblur']);
  s.sidebarFrostReady(true); // an answer from before
  assert.ok(!s.live() && s.moving());
  s.sidebarFrostGone();
  assert.ok(!s.moving());
  s.wait(1000);
  assert.deepEqual(s.take(), ['closed']);
});

test('a page that does not answer cannot hold the sidebar', () => {
  const s = opened();
  s.hide(true);
  s.paint();
  s.wait(299);
  assert.ok(s.moving());
  s.wait(1);
  assert.ok(!s.moving());
});

test('coming back to a sidebar that is about to leave keeps it, with its blur', () => {
  const s = opened();
  s.hide(true);
  s.paint();
  s.enter();
  assert.deepEqual(s.take(), ['unblur', 'blur']);
  s.sidebarFrostGone();
  s.wait(400);
  assert.ok(s.moving());
  s.sidebarFrostReady(true);
  assert.ok(s.live());
});

test('chrome pages, settings, tab switches and pinning cover or stop the blur', () => {
  const chrome = ui({ url: 'neura://newtab' });
  chrome.show(false);
  chrome.wait(1000);
  assert.ok(chrome.has('sidebar-still', 'on') && !chrome.live(), 'its picture is all it needs');
  assert.deepEqual(chrome.take(), ['open']);

  const s = opened();
  s.usable = false;
  s.wait(500);
  assert.ok(!s.live());
  assert.deepEqual(s.take(), ['unblur']);
  s.usable = true; // settings closed again
  s.wait(500);
  assert.deepEqual(s.take(), ['blur']);
  s.sidebarFrostReady(true);

  s.tab = 't2';
  s.sync();
  assert.ok(!s.live());
  assert.deepEqual(s.take(), ['blur']);

  s.show(true);
  assert.deepEqual(s.take(), ['unblur']);
  assert.ok(s.has('sidebar-still', 'on'), 'the page is still under it');
  s.wait(200);
  assert.deepEqual(s.take(), ['pin']);
  assert.ok(!s.has('sidebar-still', 'on'), 'pinned shows the desktop glass');
  s.hide(true);
  assert.ok(s.has('sidebar-still', 'on'), 'the page comes back under it');
  assert.deepEqual(s.take(), ['open']);
});

test('a tab opened from the sidebar has its picture taken before it blurs itself', () => {
  const s = opened();
  s.tab = 't2';
  s.url = 'https://b.test/';
  s.sync();
  assert.deepEqual(s.take(), ['picture']);
  assert.ok(!s.live() && !s.has('sidebar-still', 'shot'));
  s.taken();
  assert.deepEqual(s.take(), ['blur']);
  assert.ok(s.has('sidebar-still', 'shot'));

  s.tab = 't3';
  s.url = 'https://c.test/';
  s.sync();
  s.wait(500);
  assert.deepEqual(s.take(), ['picture', 'blur'], 'without an answer it blurs anyway');
});

test('a picture does not follow its address into another workspace', async () => {
  const still = { style: {} };
  const [kept, late] = await new Function('still', `
    let _frostShot = null, _frostShotUrl = 'https://a.test/';
    const state = { active_url: 'https://a.test/', active_tab_id: 't1' }, _frostLive = false, _frostTab = '', sidebarPeeking = false;
    const window = { innerWidth: 800, innerHeight: 600 }, document = { getElementById: () => still };
    const getContentViewportRect = () => ({ top: 60, width: 800, height: 540 });
    const Image = class { decode() { return Promise.resolve(); } };
    ${cut('function isChromeRenderedPage', 'function shouldUsePopupContentBlur')}
    ${cut('function sidebarInPicture', 'function setSidebarLive')}
    ${cut('function forgetSidebarFrostShot', 'function preCapturePopupBlur')}
    return (async () => {
      await takeSidebarFrostShot('data:', false);
      const kept = sidebarFrostShotFits();
      forgetSidebarFrostShot();
      await takeSidebarFrostShot('data:', false); // was still on its way
      return [kept, sidebarFrostShotFits()];
    })();
  `)(still);
  assert.deepEqual([kept, late], [true, false]);
  assert.equal(still.style.backgroundImage, '');
  assert.match(html, /if \(wsChanged\) \{\s+forgetSidebarFrostShot\(\);/);
});

test('every way of closing the sidebar takes the strip along', () => {
  const s = opened();
  s.close();
  assert.deepEqual(s.take(), ['unblur']);
  s.wait(2000);
  assert.deepEqual(s.take(), []);
  const closers = html.match(/^\s+sidebarPeeking *= *false/gm);
  assert.equal(closers.length, 1, 'close the sidebar through markSidebarClosed()');
});

// A website, as far as the injected script can tell.
function page({ readyState = 'complete' } = {}) {
  const p = { tops: [], observer: null, toggle: null, observing: false };
  class Body { append(el) { el.isConnected = true; p.el = el; } }
  class Element {
    constructor() {
      const style = { setProperty(k, v) { this[k] = v; } };
      Object.assign(this, { style, isConnected: false, open: false });
    }
    setAttribute() {}
    matches() { return this.open; }
    showPopover() {
      if (this.open || !this.isConnected) throw new Error('InvalidStateError');
      this.open = true;
      p.tops.push('strip');
      p.toggle?.({ target: this, newState: 'open' });
    }
    hidePopover() { this.open = false; }
    remove() { this.isConnected = this.open = false; if (p.el === this) p.el = null; }
  }
  const document = {
    readyState, body: new Body(), documentElement: {},
    querySelector: () => p.el || null,
    createElement: () => new Element(),
    addEventListener: (_, f) => { p.toggle = f; },
    removeEventListener: () => { p.toggle = null; },
  };
  class MutationObserver {
    constructor(f) { p.observer = f; }
    observe() { p.observing = true; }
    disconnect() { p.observing = false; }
  }
  const env = {
    document, MutationObserver, HTMLBodyElement: Body,
    addEventListener: (_, f) => { p.resize = f; }, removeEventListener: () => { p.resize = null; },
    requestAnimationFrame: (f) => setImmediate(f),
    setTimeout: (f) => { p.expire = f; return 1; }, clearTimeout: () => { p.expire = null; },
  };
  const source = rust.match(/const SIDEBAR_FROST_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];
  p.document = document;
  // devicePixelRatio changes with page zoom, so the script reads it from here each time.
  p.ratio = 2;
  const globals = Object.defineProperty({ ...env }, 'devicePixelRatio', { get: () => p.ratio });
  const strip = new Function('globals', `with (globals) return (${source})`)(globals);
  p.run = (show, px = 480) => strip(show, px, 'brightness(.5)');
  return p;
}

test('the strip waits for a finished page, then reports itself drawn', async () => {
  const p = page({ readyState: 'loading' });
  assert.equal(await p.run(true), false);
  assert.equal(p.el, undefined);
  p.document.readyState = 'interactive';
  assert.equal(await p.run(true), true);
  assert.equal(p.el.style.width, '240px');
  p.ratio = 1; // zoomed out
  p.resize();
  assert.equal(p.el.style.width, '480px');
  await p.run(true, 720); // on a screen with another scale
  assert.equal(p.el.style.width, '720px');
});

test('the strip goes back above a dialog, and back into a page that throws it out', async () => {
  const p = page();
  await p.run(true);
  p.tops.push('dialog');
  p.toggle({ target: {}, newState: 'open' });
  assert.equal(p.tops.at(-1), 'strip');
  // Some dialogs tell nobody, so every pulse does it too.
  p.tops.push('dialog');
  assert.equal(await p.run(true), true);
  assert.equal(p.tops.at(-1), 'strip');

  const strip = p.el;
  for (let i = 0; i < 50; i++) { strip.remove(); p.observer(); }
  assert.ok(p.tops.length < 20, 'a page that keeps removing it must win');
  assert.equal(await p.run(true), true);
});

test('the strip stays above sticky headers where a site replaced popovers with its own', async () => {
  const p = page();
  await p.run(true);
  assert.match(p.el.style.cssText, /z-index:2147483647!important/);
});

test('the strip returns when the page replaces its whole body', async () => {
  const p = page();
  await p.run(true);
  p.el.isConnected = p.el.open = false;
  const strip = p.el;
  p.document.body = Object.assign(Object.create(Object.getPrototypeOf(p.document.body)), { fresh: true });
  p.observer();
  assert.ok(strip.isConnected && strip.open);
});

test('the strip goes at once, and leaves nothing behind', async () => {
  const p = page();
  assert.equal(await p.run(false), false);
  await p.run(true);
  assert.equal(await p.run(false), false);
  assert.ok(!p.el && !p.observing && !p.toggle && !p.resize);
  await p.run(true);
  p.expire(); // the pulses stopped
  assert.ok(!p.el && !p.observing && !p.toggle && !p.resize);
});
