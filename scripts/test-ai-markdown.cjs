const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const page = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const part = (from, to) => {
  const start = page.indexOf(from), end = page.indexOf(to, start);
  assert(start >= 0 && end > start, `chrome.html no longer holds ${from}`);
  return page.slice(start, end);
};
const ctx = vm.createContext({});
vm.runInContext(part('function renderAiMarkdown(text)', 'function openAiLink(') +
  part('function escHtml(str)', '// A string literal for an inline handler'), ctx);
const md = text => ctx.renderAiMarkdown(text);
const a = (url, label) => `<a role="link" tabindex="0" data-ai-url="${url}" title="${url}">${label}</a>`;

test('a table with links, bold text and alignment', () => {
  const html = md('Found:\n\n| Earbuds | Rating |\n|---|---:|\n| [onn Mini](https://shop.test/ip/onn_Mini_Buds/1) | **4.5/5** from 778 |\n| a \\| b | `x` |\n| short |\n\nBye');
  assert.equal(html, '<p>Found:</p><div class="ai-table"><table><thead><tr><th>Earbuds</th><th style="text-align:right">Rating</th></tr></thead><tbody>' +
    `<tr><td>${a('https://shop.test/ip/onn_Mini_Buds/1', 'onn Mini')}</td><td style="text-align:right"><strong>4.5/5</strong> from 778</td></tr>` +
    '<tr><td>a | b</td><td style="text-align:right"><code>x</code></td></tr>' +
    '<tr><td>short</td><td style="text-align:right"></td></tr>' +
    '</tbody></table></div><p>Bye</p>');
});

test('a table never shows as raw text while it is being written', () => {
  const whole = '| A | B |\n|---|---|\n| 1 | 2 |';
  for (let n = 9; n <= whole.length; n++) assert.match(md(whole.slice(0, n)), /^<div class="ai-table">/, whole.slice(0, n));
  assert.equal(md('a | b\nplain'), '<p>a | b<br>plain</p>');
});

test('lists keep their numbers and levels', () => {
  assert.equal(md('1. One\n\n2. Two\n   - in\n     - deep\n3. Three'),
    '<ol><li>One</li><li>Two<ul><li>in<ul><li>deep</li></ul></li></ul></li><li>Three</li></ol>');
  assert.equal(md('1. **A**\n- x\n\n2. **B**'),
    '<ol><li><strong>A</strong></li></ol><ul><li>x</li></ul><ol start="2"><li><strong>B</strong></li></ol>');
  assert.equal(md('- [ ] todo\n- [x] done'), '<ul><li class="ai-task">\u2610 todo</li><li class="ai-task">\u2611 done</li></ul>');
  assert.equal(md('- one\n\nafter'), '<ul><li>one</li></ul><p>after</p>');
});

test('headings, rules, quotes and code', () => {
  assert.equal(md('# A\n##### B ##\n---\n***'), '<h1>A</h1><h4>B</h4><hr><hr>');
  assert.equal(md('> one\n> - two'), '<blockquote><p>one</p><ul><li>two</li></ul></blockquote>');
  assert.equal(md('```js\nif (a < b) {\n  **x**\n}\n\n| a |\n```\nend'), '<pre><code>if (a &lt; b) {\n  **x**\n}\n\n| a |</code></pre><p>end</p>');
  assert.equal(md('- run\n  ```\n  ls\n    -a\n  ```'), '<ul><li>run<pre><code>ls\n  -a</code></pre></li></ul>');
  assert.equal(md('~~~\nstill writing'), '<pre><code>still writing</code></pre>');
});

test('words inside a line', () => {
  assert.equal(md('***a*** **b *c* d** _e_ __f__ ~~g~~'),
    '<p><strong><em>a</em></strong> <strong>b <em>c</em> d</strong> <em>e</em> <strong>f</strong> <del>g</del></p>');
  assert.equal(md('2 * 3 * 4, snake_case_name, 5*6*7'), '<p>2 * 3 * 4, snake_case_name, 5*6*7</p>');
  assert.equal(md('one<br>two &amp; AT&T \\*not\\*'), '<p>one<br>two &amp; AT&amp;T *not*</p>');
  assert.equal(md('`$& $1`'), '<p><code>$&amp; $1</code></p>');
});

test('web addresses become links', () => {
  assert.equal(md('See https://a.test/x_y_z?a=1&b=2.'), `<p>See ${a('https://a.test/x_y_z?a=1&amp;b=2', 'https://a.test/x_y_z?a=1&amp;b=2')}.</p>`);
  assert.equal(md('(https://a.test/w_(x)) **https://b.test**'),
    `<p>(${a('https://a.test/w_(x)', 'https://a.test/w_(x)')}) <strong>${a('https://b.test', 'https://b.test')}</strong></p>`);
  assert.equal(md('**[A `b`](https://a.test "t")** <https://c.test>'),
    `<p><strong>${a('https://a.test', 'A <code>b</code>')}</strong> ${a('https://c.test', 'https://c.test')}</p>`);
  assert.equal(md('![cat](https://a.test/c.png)'), `<p>${a('https://a.test/c.png', 'cat')}</p>`);
  assert.equal(md('[](https://a.test/b\\_c)'), `<p>${a('https://a.test/b_c', 'https://a.test/b_c')}</p>`);
  assert.equal(md('[here](/ip/1)'), '<p>here</p>');
});

test('nothing a website says can become code', () => {
  for (const evil of ['<img src=x onerror=alert(1)>', '[x](javascript:alert(1))', '[x](https://a.test/"onclick="alert(1))',
    '| <script>1</script> |\n|---|\n| <b onclick=x> |', '`<img>`', '![x](https://a.test/"><img>)', '\uE0000\uE001', '[`<i>`](https://a.test/`<u>`)']) {
    const html = md(evil);
    const tags = html.match(/<[^>]*>/g) || [];
    for (const tag of tags) assert.match(tag, /^<\/?(p|code|br|div class="ai-table"|div|table|thead|tbody|tr|th|td|a|a role="link" tabindex="0" data-ai-url="[^"<>]*" title="[^"<>]*")>$/, evil);
    assert.doesNotMatch(html, /data-ai-url="(?!https?:|mailto:)/);
  }
});

test('odd and huge answers stay fast', () => {
  const start = Date.now();
  for (const bit of ['>', '[', '**', '- ', '|', '`', '_a', '(https://a', '1. ', '![](', '\\', '~~~\n', '> - ']) md(bit.repeat(20000 / bit.length));
  assert(Date.now() - start < 3000, `${Date.now() - start} ms`);
  assert.equal(md(''), '');
  assert.equal(md(null), '');
  assert.equal(md('<think>secret</think>Hi'), '<p>Hi</p>');
});
