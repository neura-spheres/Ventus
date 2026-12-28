const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const source = html.match(/<script>([\s\S]*)<\/script>/)[1];
new Function(source);

function load(names, globals) {
  const context = vm.createContext(globals);
  for (const name of names) {
    const at = source.indexOf('function ' + name + '(');
    assert.ok(at >= 0, name);
    vm.runInContext(source.slice(at, source.indexOf('\n}', at) + 2), context);
  }
  return context;
}

test('missing history sources stay distinct from unnamed installations', () => {
  const ui = load(['historyDevice', 'historyDeviceName'], {historyDevices: [
    {ids: ['here'], this: true}, {ids: ['phone'], name: 'Pixel'}, {ids: ['']}
  ]});
  assert.equal(ui.historyDeviceName('here'), 'This computer');
  assert.equal(ui.historyDeviceName('phone'), 'Pixel');
  assert.equal(ui.historyDeviceName(''), 'Source not recorded');
  assert.equal(ui.historyDeviceName('a12345bc'), 'Device a12345');
});
