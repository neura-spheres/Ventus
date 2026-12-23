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

test('one Allow covers the chat, except for what only a person can do', () => {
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
    document:{getElementById:id => nodes[id] ??= {classList:{remove(){}}},querySelector:()=>null},
    send:(cmd,data)=>{ if(cmd==='AiDecision') decisions.push([data.id,data.allow]); },
    removeAiToolStatuses(){},setAiPrimaryButtonMode(){},renderAiSidebar(){},resetAiStreamState(){},setAiAttachments(){},
  });
  vm.runInContext('const syncOutsideStatus=()=>{};' + block('let assistantFree =', 'function sendAiMessage()') +
    block('function finishAiBusy()', 'function scrollAiToBottom()') + block('function emptyAiChat()', 'function aiClear()') +
    'const ui={' + block('  reviewAgentAction(', '  setChatGptAccount(') + '}', ctx);
  const run = code => vm.runInContext(code, ctx);
  function review(id, kind='navigate') {
    ctx.payload = {id, details:'full details', prompt:{kind,url:'https://shop.test/item?q=123'}};
    run('ui.reviewAgentAction(payload)');
  }
  review(1);
  assert.equal(nodes['agent-question'].textContent,'Open shop.test?');
  assert.equal(nodes['agent-more'].open,false);
  assert.equal(nodes['agent-scope'].hidden,false);
  run('decideAgent(true,true)');
  review(2,'click_element');
  assert.equal(decisions.length,1,'asked each time');
  run('decideAgent(true)');
  review(3,'type_text');
  run('finishAiBusy();aiStreaming=true');
  review(4,'click_element');
  assert.deepEqual(decisions,[[1,true],[2,true],[3,true],[4,true]]);
  for (const kind of ['login','verify','continue']) {
    review(5,kind);
    assert.equal(decisions.length,4,kind);
    assert.equal(nodes['agent-always'].hidden,true);
  }
  run('decideAgent(true)');
  run('agentPaused=true');
  review(6);
  assert.equal(nodes['agent-always'].disabled,true);
  assert.equal(decisions.length,5,'paused');
  run('agentPaused=false;decideAgent(false)');
  review(7);
  assert.equal(decisions.length,6,'a declined step ends it');
  run('decideAgent(true);emptyAiChat();aiStreaming=true');
  review(8);
  assert.equal(decisions.length,7,'a new chat asks again');
});

test('an outside app gets the same prompts, and a late one never lands in the assistant', () => {
  const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
  const block = (first, last) => html.slice(html.indexOf(first), html.indexOf(last, html.indexOf(first)));
  const nodes = {}, decisions = [], all = [];
  const ctx = vm.createContext({
    URL, aiStreaming:false, aiStreamStopped:false, toast(){},
    document:{getElementById:id => nodes[id] ??= {classList:{contains:()=>false}}},
    send:(cmd,data)=>{ if(cmd==='AiDecision') { decisions.push([data.id,data.allow]); all.push(data.all); } },
  });
  vm.runInContext("let ask='once';const outsideRules=()=>({ask}),syncOutsideStatus=()=>{};" +
    block('let assistantFree =', 'function sendAiMessage()') +
    'const ui={' + block('  outsideAgentEnded(', '  setChatGptAccount(') + '}', ctx);
  const review = (id, outside, prompt) => {
    ctx.payload = {id, outside, details:'', prompt};
    vm.runInContext('ui.reviewAgentAction(payload)', ctx);
  };
  review(1, null, {kind:'click_element',url:'https://shop.test'});
  assert.deepEqual(decisions, [[1,false]], 'the assistant is idle, so nothing may ask for it');

  review(2, 'Claude Code', {kind:'outside',url:'https://shop.test/a',label:'Claude Code'});
  assert.equal(nodes['agent-question'].textContent, 'Let Claude Code use Ventus?');
  assert.match(nodes['agent-context'].textContent, /shop\.test/);
  assert.equal(nodes['agent-always'].hidden, true, 'asking each time is a setting');
  assert.equal(nodes['agent-controls'].hidden, false);
  assert.equal(nodes['agent-stop'].hidden, false);
  assert.equal(decisions.length, 1);
  vm.runInContext("ask='step';decideAgent(true)", ctx);
  assert.equal(nodes['agent-task'].textContent, 'Claude Code can use Ventus');

  review(3, 'Claude Code', {kind:'navigate',url:'https://shop.test/b'});
  vm.runInContext('decideAgent(true);ui.outsideAgentEnded(false)', ctx);
  assert.equal(nodes['agent-controls'].hidden, false, 'another app still has permission');
  vm.runInContext('ui.outsideAgentEnded(true)', ctx);
  assert.equal(nodes['agent-controls'].hidden, true);
  review(4, 'Codex', {kind:'navigate',url:'https://shop.test/c'});
  assert.deepEqual(decisions, [[1,false],[2,true],[3,true]], 'one app never inherits the answer another got');
  assert.deepEqual(all, [undefined,false,false], 'asking each time never covers the session');

  review(5, 'Codex', {kind:'outside',url:'https://shop.test/c',label:'Codex'});
  vm.runInContext("ask='once';decideAgent(true)", ctx);
  assert.equal(all.at(-1), true);
  assert.equal(nodes['agent-task'].textContent, 'Codex controls Ventus');
});

function inspect(text, args = {}) {
  const location = new URL('https://example.test/anything');
  const document = {title:'Fixture', body:{innerText:text}, querySelector:()=>null, querySelectorAll:()=>[]};
  const page = vm.runInNewContext('(' + source + ')', {document,location,URL});
  return page('read_page', args, 'scan', location.href);
}

test('verification and unavailable pages cannot count as readable sources', () => {
  assert.match(inspect('Halaman Tidak Tersedia\nSilakan log in dan coba lagi').error,/unavailable/);
  assert.equal(inspect('Our systems have detected unusual traffic from your computer network.').handoff,'verify');
  assert.equal(inspect('Checking your browser before accessing example.test').handoff,'verify');
});

test('long documents support deterministic continuation and literal search', () => {
  const body = 'A'.repeat(22000) + '\nSession 7 • Museo de Arte\n' + 'B'.repeat(5000);
  let full = '', offset = 0;
  do {
    const result = inspect(body,{offset});
    full += result.text;
    offset = result.next_offset;
  } while (offset != null);
  assert.equal(full, body);
  assert.match(inspect(body,{find:'museo de arte'}).text,/Session 7/);
  assert.ok(inspect(body,{find:'missing'}).no_match);
});

test('same document preserves unchanged IDs and expires a changed control', () => {
  const {button} = fixture();
  const document = {body:{innerText:'Test'},querySelectorAll:()=>[button],elementFromPoint:()=>button};
  const location = new URL('https://example.test/');
  const page = vm.runInNewContext('(' + source + ')',{document,location,innerWidth:800,innerHeight:600});
  const scan = id => page('get_page_interactive_elements',{},id,location.href)[0].element_id;
  const first = scan('one');
  assert.equal(scan('two'),first);
  button.innerText = 'Updated';
  assert.notEqual(scan('three'),first);
  assert.ok(page('click_element',{element_id:first},'review',location.href).stale);
});
