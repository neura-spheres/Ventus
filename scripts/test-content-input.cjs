const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../src/runtime/scripts.rs'), 'utf8')
  .replace(/\r\n/g, '\n');

function slice(from, to) {
  const start = source.indexOf(from);
  const end = source.indexOf(to, start);
  assert(start >= 0 && end > start, `scripts.rs no longer holds: ${from}`);
  return source.slice(start, end);
}

// The part of the content script that reacts to keys, the wheel and fullscreen calls.
const script = slice('  const wrapNative =', '  // All tabs share one network process.') +
  slice("  window.addEventListener('dragend'", '  // Signal Rust when cursor enters');

function page({fullscreen = false} = {}) {
  const handlers = {};
  const sent = [];
  const timers = [];
  const addEventListener = (type, handler) => (handlers[type] ||= []).push(handler);
  const window = {addEventListener, __neuraContentFullscreen: fullscreen};
  const Element = {prototype: {requestFullscreen() {}, webkitRequestFullscreen() {}}};
  vm.runInContext(script, vm.createContext({
    window, Element, document: {addEventListener}, post: message => sent.push({...message}),
    setTimeout: callback => timers.push(callback),
  }));
  return {
    sent,
    Element,
    // `claimed` stands for a page handler that calls preventDefault after ours has run.
    fire(type, init, {claimed = false} = {}) {
      const event = {
        isTrusted: true, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false,
        repeat: false, defaultPrevented: false, key: '', keyCode: 0, ...init,
        preventDefault() { this.defaultPrevented = true; },
        stopPropagation() {}, stopImmediatePropagation() {},
      };
      for (const handler of handlers[type] || []) handler(event);
      if (claimed) event.preventDefault();
      while (timers.length) timers.shift()();
    },
  };
}

test('modified clicks only hint placement and never cancel the native request', () => {
  const handlers = {}, sent = [];
  const window = {
    addEventListener(type, handler) { handlers[type] = handler; },
    chrome: {webview: {postMessage(message) { sent.push(JSON.parse(message)); }}},
  };
  window.top = window;
  const code = slice('const LINK_CLICK_SCRIPT: &str = r#"', '"#;').split('\n').slice(1).join('\n');
  vm.runInNewContext(code, {window, URL});
  const frame = {...window, addEventListener() { assert.fail('iframe listener'); }};
  vm.runInNewContext(code, {window: frame, URL});
  window.chrome.webview.postMessage = () => assert.fail('used a replaced postMessage');
  const href = 'https://example.org/page';
  const link = {href, matches: () => true, hasAttribute: () => false};
  function click(init) {
    let prevented = false;
    const event = {type: 'click', button: 0, isTrusted: true, shiftKey: false,
      composedPath: () => [link], preventDefault() { prevented = true; }, ...init};
    handlers[event.type](event);
    return prevented;
  }
  assert.equal(click({}), false);
  assert.equal(click({ctrlKey: true, defaultPrevented: true}), false);
  assert.equal(click({ctrlKey: true, isTrusted: false}), false);
  assert.equal(click({type: 'auxclick', button: 2}), false);
  assert.equal(click({ctrlKey: true, altKey: true}), false);
  link.hasAttribute = () => true;
  click({ctrlKey: true});
  link.hasAttribute = () => false;
  for (const url of ['mailto:user@example.org', 'javascript:void(0)']) {
    link.href = url;
    click({ctrlKey: true});
  }
  assert.deepEqual(sent, []);
  link.href = href;
  assert.equal(click({ctrlKey: true}), false);
  assert.equal(click({type: 'auxclick', button: 1}), false);
  assert.equal(click({ctrlKey: true, shiftKey: true}), false);
  link.href = {baseVal: '/page'};
  link.baseURI = href;
  assert.equal(click({type: 'auxclick', button: 1, shiftKey: true}), false);
  assert.deepEqual(sent, [false, false, true, true].map(foreground =>
    ({cmd: 'link_click_hint', key: '__LINK_KEY__', url: href, foreground})));
});

const zoomKeys = [
  [{keyCode: 187, key: '='}, {cmd: 'zoom_delta', delta: 0.1}],
  [{keyCode: 107, key: '+'}, {cmd: 'zoom_delta', delta: 0.1}],
  [{keyCode: 189, key: '-'}, {cmd: 'zoom_delta', delta: -0.1}],
  [{keyCode: 109, key: '-'}, {cmd: 'zoom_delta', delta: -0.1}],
  [{keyCode: 48, key: '0'}, {cmd: 'zoom_reset'}],
  [{keyCode: 96, key: '0'}, {cmd: 'zoom_reset'}],
];

test('zoom keys zoom only when the page does not claim them', () => {
  for (const [key, message] of zoomKeys) {
    const p = page();
    p.fire('keydown', {...key, ctrlKey: true});
    assert.deepEqual(p.sent, [message], `keyCode ${key.keyCode}`);
    p.fire('keydown', {...key, ctrlKey: true}, {claimed: true});
    p.fire('keydown', {...key, ctrlKey: true, altKey: true}); // AltGr types characters
    p.fire('keydown', {...key, ctrlKey: true, isTrusted: false});
    p.fire('keydown', key);
    assert.deepEqual(p.sent, [message], `keyCode ${key.keyCode}`);
  }
});

test('ctrl+wheel zooms only when the page does not claim it', () => {
  const p = page();
  p.fire('wheel', {ctrlKey: true, deltaY: -100});
  p.fire('wheel', {ctrlKey: true, deltaY: 100});
  p.fire('wheel', {ctrlKey: true, deltaY: 100}, {claimed: true});
  p.fire('wheel', {deltaY: 100});
  assert.deepEqual(p.sent, [{cmd: 'zoom_delta', delta: 0.1}, {cmd: 'zoom_delta', delta: -0.1}]);
});

test('a page cannot ask Ventus for fullscreen', () => {
  const p = page();
  p.fire('keydown', {key: 'F11', keyCode: 122, isTrusted: false});
  p.Element.prototype.requestFullscreen();
  p.Element.prototype.webkitRequestFullscreen();
  p.fire('fullscreenchange', {});
  assert.deepEqual(p.sent, []);
});

test('a page cannot drive tabs or panels with fake shortcuts', () => {
  const p = page();
  for (const init of [{key: 'Tab'}, {key: 't'}, {key: 'T', shiftKey: true}, {key: 'h'}, {key: 'j'}]) {
    p.fire('keydown', {...init, ctrlKey: true, isTrusted: false});
  }
  assert.deepEqual(p.sent, []);
});

test('Escape still leaves fullscreen', () => {
  const p = page({fullscreen: true});
  p.fire('keydown', {key: 'Escape', keyCode: 27});
  assert.deepEqual(p.sent, [{cmd: 'content_fullscreen_change', active: false}]);
});
