const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const start = html.indexOf('function isMathExpr(q) {');
const end = html.indexOf('/** Format a number for display', start);
assert(start >= 0 && end > start, 'chrome.html no longer holds isMathExpr/evaluateMath');

function calculator() {
  const compiled = [];
  const ctx = vm.createContext({compiled});
  vm.runInContext(html.slice(start, end), ctx);
  // Record every body evaluateMath hands to new Function.
  vm.runInContext(`
    const RealFunction = Function;
    globalThis.Function = function (...args) { compiled.push(args[args.length - 1]); return RealFunction(...args); };
  `, ctx);
  return {evaluate: q => vm.runInContext(`evaluateMath(${JSON.stringify(q)})`, ctx), compiled};
}

test('the calculator still answers math', () => {
  const {evaluate} = calculator();
  assert.equal(evaluate('2+3'), 5);
  assert.equal(evaluate('2^10'), 1024);
  assert.equal(evaluate('1e3*2'), 2000);
  assert.equal(evaluate('sin30+1'), 1.5);
});

test('non-math input never reaches new Function in the privileged chrome', () => {
  const {evaluate, compiled} = calculator();
  for (const q of ['[][(![]+[])[+[]]+(![]+[])[!+[]+!+[]]]()', '[]()!+1', '1;alert(1)', '(1)[0]+1', 'x=1']) {
    assert.equal(evaluate(q), null, q);
  }
  assert.deepEqual(compiled, []);
});
