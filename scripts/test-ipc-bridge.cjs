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
