const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync(process.env.POPUP_SOURCE || 'assets/extensions/ubol/js/scripting/prevent-popup.js', 'utf8');

function closes(url, except) {
  let closed = false;
  const self = {
    preventPopupTarget: new URL(url),
    preventPopupDetails: [{
      block: {hostnames: [], regexes: ['ad', JSON.stringify([{re: 'ad', xto: except}])]},
      allow: {hostnames: [], regexes: []},
    }],
    close() { closed = true; },
  };
  self.top = self;
  vm.runInNewContext(source, {self});
  return closed;
}

// Ventus patch in the uBOL bundle. Re-apply it after an update if this fails.
test('a popup to the first excepted site stays open', () => {
  assert.equal(closes('https://ads.test/', ['whale-alert.io']), true);
  assert.equal(closes('https://whale-alert.io/ad', ['whale-alert.io']), false);
  assert.equal(closes('https://other.test/ad', ['aaaa.test', 'other.test']), false);
});
