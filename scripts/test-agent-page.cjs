const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../src/ai/agent-page.js'), 'utf8');

function fixture() {
  const href = 'https://example.test/form';
  const field = {
    type: 'text', name: 'product', value: 'A',
    matches: selector => selector === 'input,select,textarea',
  };
  let clicks = 0;
  const button = {
    innerText: 'Send', type: 'submit', isConnected: true,
    form: { action: href, elements: [field], method: 'post' },
    matches: () => false,
    closest: () => null,
    getAttribute: () => null,
    hasAttribute: () => false,
    checkVisibility: () => true,
    getBoundingClientRect: () => ({width: 80, height: 40, left: 0, right: 80, top: 0, bottom: 40}),
    contains: node => node === button,
    click: () => { clicks++; },
  };
  const document = {
    body: {innerText: 'Order'},
    querySelectorAll: () => [button],
    elementFromPoint: () => button,
  };
  const page = vm.runInNewContext('(' + source + ')', {
    document, location: {href}, innerWidth: 800, innerHeight: 600,
  });
  const [args] = page('get_page_interactive_elements', {}, 'scan', href);
  const click = stage => page('click_element', args, stage, href);
  return {click, button, field, clicks: () => clicks};
}

test('a button needs a matching review, consumed exactly once', () => {
  const {click, clicks} = fixture();
  assert.ok(click('commit').error);
  assert.match(click('preview').review, /Send/);
  assert.equal(clicks(), 0);
  assert.ok(click('commit').dispatched);
  assert.ok(click('commit').error);
  assert.equal(clicks(), 1);
});

for (const [name, change] of [
  ['detached control', ({button}) => { button.isConnected = false; }],
  ['changed form value', ({field}) => { field.value = 'B'; }],
  ['changed destination', ({button}) => { button.form.action = 'https://other.test/'; }],
  ['renamed control', ({button}) => { button.innerText = 'Buy'; }],
]) {
  test('approval becomes stale after ' + name, () => {
    const state = fixture();
    assert.ok(state.click('preview').review);
    change(state);
    assert.ok(state.click('commit').error);
    assert.equal(state.clicks(), 0);
  });
}

test('a filled password field prevents agent submission and stays out of the preview', () => {
  const {field, click, clicks} = fixture();
  field.type = 'password';
  field.value = 'fixture-secret';
  const preview = click('preview');
  assert.ok(preview.error);
  assert.doesNotMatch(JSON.stringify(preview), /fixture-secret/);
  assert.ok(click('commit').error);
  assert.equal(clicks(), 0);
});

for (const [title, result] of [
  ['Login Required\nLooks like you’re not logged in yet.', {handoff:'login'}],
  ['Silakan masuk untuk melanjutkan', {handoff:'login'}],
  ['Verify you are human', {handoff:'verify'}],
  ['Loading...', {loading:true}],
  ['Check the product price or log in for discounts', 'Check the product price or log in for discounts'],
]) {
  test('page observation handles ' + title.split('\n')[0], () => {
    const href = 'https://example.test/product';
    const document = {body:{innerText:title}};
    const page = vm.runInNewContext('(' + source + ')', {document, location:{href}});
    assert.deepEqual(JSON.parse(JSON.stringify(page('get_page_text', {}, 'scan', href))), result);
    document.body.innerText = 'Product ready';
    assert.equal(page('get_page_text', {}, 'scan2', href), 'Product ready');
  });
}

test('an unavailable page never counts as a verified product', () => {
  const href = 'https://example.test/product';
  const page = vm.runInNewContext('(' + source + ')', {
    document:{body:{innerText:'503 Service Unavailable'}}, location:{href},
  });
  assert.match(page('check_page', {}, 'scan', href).error, /unavailable/);
});

test('remembered visits apply only to HTTPS navigation on one origin for one task', () => {
  const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
  function block(first, last) {
    const start = html.indexOf(first);
    const end = html.indexOf(last, start);
    assert.ok(start >= 0 && end > start);
    return html.slice(start,end);
  }
  const nodes = {};
  const decisions = [];
  const ctx = vm.createContext({
    URL, aiStreaming:true, aiStreamStopped:false,
    document:{getElementById:id => nodes[id] ??= {},querySelector:()=>null},
    send:(cmd,data)=>{ if(cmd==='AiDecision') decisions.push(data.id); },
    removeAiToolStatuses(){},setAiPrimaryButtonMode(){},renderAiSidebar(){},
  });
  vm.runInContext(block('const allowedVisits =', 'function sendAiMessage()') +
    block('function finishAiBusy()', 'function scrollAiToBottom()') +
    'const ui={' + block('  reviewAgentAction(', '  setChatGptAccount(') + '}', ctx);
  function review(id, kind='navigate', url='https://shop.test/item?q=123') {
    ctx.payload = {id, details:'full details', prompt:{kind,url}};
    vm.runInContext('ui.reviewAgentAction(payload)',ctx);
  }
  review(1);
  assert.equal(nodes['agent-question'].textContent,'Open shop.test?');
  assert.equal(nodes['agent-more'].open,false);
  vm.runInContext('decideAgent(true,true)',ctx);
  review(2);
  assert.deepEqual(decisions,[1,2]);
  for (const [kind,url] of [['navigate','https://other.shop.test'],['navigate','https://shop.test:8080'],
      ['navigate','http://shop.test'],['click_element'],['type_text'],['login'],['new_tab']]) {
    review(3,kind,url);
    assert.equal(decisions.length,2);
  }
  vm.runInContext('agentPaused=true',ctx);
  review(4);
  assert.equal(nodes['agent-always'].disabled,true);
  vm.runInContext('finishAiBusy();aiStreaming=true',ctx);
  review(5);
  assert.deepEqual(decisions,[1,2]);
});
