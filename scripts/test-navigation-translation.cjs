const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../src/app.rs'), 'utf8');
const probe = source.match(/fn translate_probe_js\(\)[\s\S]*?r#"([\s\S]*?)"#/)[1];
const restore = source.match(/if lang == "__original__" \{\s*return r#"([\s\S]*?)"#/)[1];

function page(origin, policy) {
  const messages = [], writes = [];
  const window = {origin, ipc: {postMessage: value => messages.push(JSON.parse(value))}};
  window.top = window;
  const location = {protocol: 'https:', hostname: 'work.example.test', reload() { this.reloaded = true; }};
  const document = {
    querySelectorAll: () => policy ? [{content: policy}] : [],
    querySelector: () => null,
    set cookie(value) { writes.push(value); },
  };
  return {context: {window, self: window, document, location}, messages, writes};
}

test('checking translation eligibility only reads the document', () => {
  for (const [policy, expected] of [[null, 'translate_available'], ["script-src 'none'", 'translate_unavailable']]) {
    const {context, messages, writes} = page('https://work.example.test', policy);
    vm.runInNewContext(probe, context);
    assert.deepEqual(messages.map(m => m.cmd), [expected]);
    assert.deepEqual(writes, []);
  }
});

test('only explicit restore clears the translation cookie on an eligible page', () => {
  const opaque = page('null');
  vm.runInNewContext(probe, opaque.context);
  vm.runInNewContext(restore, opaque.context);
  assert.deepEqual(opaque.messages, []);
  assert.deepEqual(opaque.writes, []);
  const normal = page('https://work.example.test');
  vm.runInNewContext(restore, normal.context);
  assert.equal(normal.context.location.reloaded, true);
  assert(normal.writes.includes('googtrans=; Max-Age=0; Path=/; Domain=example.test'));
  assert(normal.writes.every(value => value.startsWith('googtrans=; Max-Age=0;')));
});
