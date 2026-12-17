const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

// The exact line wry injects on document creation.
const source = fs.readFileSync('vendor/wry-0.38.2/src/webview2/mod.rs', 'utf8');
const bridge = source.match(/r#"(Object\.defineProperty\(window, 'ipc'.*?)"#/)[1];

test('a page may declare its own top-level ipc without breaking window.ipc', () => {
  const sent = [];
  const ctx = vm.createContext({chrome: {webview: {postMessage: s => sent.push(s)}}});
  vm.runInContext('var window = globalThis;', ctx);
  vm.runInContext(bridge, ctx);
  // Google Docs' homescreen bundle does this; a non-configurable window.ipc made it a SyntaxError.
  vm.runInContext('let ipc = 1; class Other {}', ctx);
  vm.runInContext('window.ipc.postMessage("ok")', ctx);
  assert.deepEqual(sent, ['ok']);
});

test('a page cannot read the password script key', () => {
  const scripts = fs.readFileSync('src/runtime/scripts.rs', 'utf8').replace(/\r\n/g, '\n');
  const start = scripts.indexOf('  const pwdKey = __PWD_KEY__;');
  const end = scripts.indexOf('  const vis = (el) => {', start);
  assert(start >= 0 && end > start, 'scripts.rs no longer holds the password script post()');
  const sent = [];
  const leaked = [];
  const ctx = vm.createContext({sent, leaked, chrome: {webview: {postMessage: s => sent.push(s)}}});
  vm.runInContext('var window = globalThis;', ctx);
  vm.runInContext(scripts.slice(start, end).replace('__PWD_KEY__', '"secret"'), ctx);
  // What a hostile page can do once its own scripts run.
  vm.runInContext(`
    Object.prototype.toJSON = function () { if (this.key) leaked.push(this.key); return this; };
    window.chrome.webview.postMessage = s => leaked.push(s);
    post({cmd: 'pwd_fill_request', field: {x: 1}});
  `, ctx);
  assert.deepEqual(leaked, []);
  assert.equal(sent.length, 1);
  assert.equal(JSON.parse(sent[0]).key, 'secret');
});

test('only the user\'s own submit, click or Enter offers to save a password', () => {
  const scripts = fs.readFileSync('src/runtime/scripts.rs', 'utf8').replace(/\r\n/g, '\n');
  const start = scripts.indexOf("  // Only the user's own submit, click or Enter");
  const end = scripts.indexOf('})();', start);
  assert(start >= 0 && end > start, 'scripts.rs no longer holds the password capture listeners');
  const handlers = {};
  const captured = [];
  const ctx = vm.createContext({
    document: {addEventListener: (type, fn) => (handlers[type] ||= []).push(fn)},
    setTimeout: fn => fn(),
  });
  vm.runInContext('const hasAnyPw = () => true;', ctx);
  ctx.record = () => captured.push(1);
  vm.runInContext('const capture = () => record();', ctx);
  vm.runInContext(scripts.slice(start, end), ctx);
  const button = {closest: () => button};
  const input = {tagName: 'INPUT'};
  const fire = (type, init) => handlers[type].forEach(fn => fn(init));
  for (const isTrusted of [false, true]) {
    fire('submit', {isTrusted});
    fire('click', {isTrusted, target: button});
    fire('keydown', {isTrusted, key: 'Enter', target: input});
  }
  assert.equal(captured.length, 3);
});
