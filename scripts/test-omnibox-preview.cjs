const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8').replace(/\r\n/g, '\n');
function preview(value, target = 'url') {
  const input = {
    value, dataset: {}, select() { this.setSelectionRange(0, this.value.length); },
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
  };
  const panel = {classList: {contains: () => true}, querySelectorAll: () => []};
  const ctx = vm.createContext({
    URL, document: {getElementById: () => panel}, getSuggestionInput: () => input,
    hideSuggestions() {}, suggestionDraft: null, activeSuggestionIndex: -1,
    activeSuggestions: [
      {icon: 'globe', url: 'https://chatgpt.com/'},
      {icon: 'globe', url: 'https://www.chrome.com/docs?q=1'},
      {icon: 'globe', url: 'https://example.org/'},
    ],
  });
  for (const name of ['withoutBlob', 'clearUrlSelection', 'typedInputValue', 'clearInline',
    'inlineAcceptKey', 'acceptInline', 'commitSuggestionPreview', 'hasInline', 'setInlineCompletion', 'isPreviewingSuggestion', 'suggestionFillText',
    'restoreSuggestionDraft', 'handleSuggestionKey', 'updateSuggestionHighlight', 'chooseSuggestion']) {
    const start = html.indexOf('function ' + name + '(');
    assert.ok(start >= 0, name);
    vm.runInContext(html.slice(start, html.indexOf('\n}', start) + 2), ctx);
  }
  return {
    input, ctx,
    press(key) {
      const e = {key, preventDefault() {}, stopPropagation() {}};
      if (!ctx.handleSuggestionKey(e, target)) ctx.acceptInline(e, input);
    },
    selected() { return input.value.slice(input.selectionStart, input.selectionEnd); },
  };
}

test('arrow previews select only the suffix and Escape restores the typed prefix', () => {
  const {input, press, selected} = preview('c');
  press('ArrowDown');
  assert.equal(input.value, 'chatgpt.com');
  assert.equal(selected(), 'hatgpt.com');
  press('ArrowDown');
  assert.equal(selected(), 'hrome.com/docs?q=1');
  press('ArrowDown');
  assert.equal(input.value, 'https://example.org');
  assert.equal(selected(), '');
  press('ArrowUp');
  assert.equal(selected(), 'hrome.com/docs?q=1');
  press('Escape');
  assert.equal(input.value, 'c');
  assert.equal(selected(), '');
});

test('an existing completion keeps the typed case and Enter opens the original URL', () => {
  const {input, ctx, press, selected} = preview('Ch');
  ctx.setInlineCompletion(input, 2, 'Chrome.com', 'https://chrome.com/');
  press('ArrowDown');
  assert.equal(input.value, 'Chatgpt.com');
  assert.equal(selected(), 'atgpt.com');
  let destination;
  ctx.navigateWithSuggestion = url => { destination = url; };
  press('Enter');
  assert.equal(destination, 'https://chatgpt.com/');
});

test('Tab and ArrowRight commit the preview before Escape', () => {
  for (const key of ['Tab', 'ArrowRight']) {
    const {press, selected, input, ctx} = preview('c');
    press('ArrowDown');
    press(key);
    assert.equal(ctx.activeSuggestionIndex, -1);
    assert.equal(ctx.suggestionDraft, null);
    assert.equal(selected(), '');
    press('Escape');
    assert.equal(input.value, 'chatgpt.com');
  }
});

test('explicit URL prefixes and search text keep the typed portion', () => {
  for (const prefix of ['www.ch', 'https://www.ch']) {
    const {press, selected} = preview(prefix);
    press('ArrowDown');
    press('ArrowDown');
    assert.equal(selected(), 'rome.com/docs?q=1');
  }
  const {ctx, press, selected} = preview('chat');
  ctx.activeSuggestions[0] = {icon: 'search', url: 'chat history'};
  press('ArrowDown');
  assert.equal(selected(), ' history');
});

test('current address and new-tab previews restore the original value', () => {
  for (const target of ['url', 'newtab']) {
    const {input, press, selected} = preview('c', target);
    if (target === 'url') input.dataset.showingCurrent = '1';
    press('ArrowDown');
    assert.equal(selected(), '');
    press('Escape');
    assert.equal(input.value, 'c');
    assert.equal(selected(), target === 'url' ? 'c' : '');
  }
});
