const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');

const html = readFileSync(join(__dirname, '../src/ui/chrome.html'), 'utf8').replace(/\r\n/g, '\n');
const cut = (from, to) => {
  const start = html.indexOf(from);
  assert.ok(start >= 0, from);
  return html.slice(start, html.indexOf(to, start));
};
const source = cut('const BROWSER_LOGOS = {', '\nfunction newBookmarkFolder') + cut('function escHtml(', '\n// Minimal GitHub');

function openWindow({ welcome = false, bar = true } = {}) {
  const sent = [], notices = [];
  const overlay = { style: { display: 'none' }, focus() {}, classList: { contains: () => welcome } };
  // Rows as they are drawn, with the parts that change afterwards.
  let rows = [];
  const list = {
    set innerHTML(html) {
      rows = [...html.matchAll(/<button class="bmi-row" data-state="(\w*)" aria-disabled="(\w+)"/g)].map(([, state, disabled]) => {
        const parts = { '.bmi-arc': { style: {} }, '.bmi-detail': { innerHTML: '' } };
        return { dataset: { state }, disabled, detail: parts['.bmi-detail'], querySelector: name => parts[name], setAttribute(_, value) { this.disabled = String(value); } };
      });
      this.html = html;
    },
    contains: () => false,
    querySelectorAll: () => rows,
  };
  const note = {};
  const document = {
    activeElement: overlay,
    getElementById: () => overlay,
    querySelector: () => ({ focus() {} }),
    querySelectorAll: name => ({ '.bmi-list': [list], '.bmi-note': [note] })[name],
  };
  const window = { __neura: { mediaNotice: (...args) => notices.push(args) } };
  const state = { settings: { appearance: { show_bookmarks_bar: bar } } };
  const ui = new Function('document', 'send', 'window', 'state', 'isOnboardingOpen', 'getComputedStyle', 'setTimeout', 'motionReduced', `${source}
    return {openBookmarkImport, loadBookmarkSources, closeBookmarkImport, importBookmarks, bookmarksImported,
      sources(list) { bmImport.sources = list; renderBookmarkImport(); }};`)(
    document, (...args) => sent.push(args), window, state, () => welcome, () => ({ transform: 'none' }), run => run(), () => true);
  if (welcome) ui.loadBookmarkSources(); else ui.openBookmarkImport();
  return { ...ui, sent, notices, list: () => list.html, row: i => rows[i], note };
}

const chrome = { path: "C:\\Users\\O'Neil\\Chrome\\Default", browser: 'Google Chrome', profile: '<Home>', count: 1 };

test('lists the browsers and imports the chosen one once', () => {
  const ui = openWindow();
  assert.deepEqual(ui.sent.pop(), ['BookmarkImportSources']);
  assert.match(ui.list(), /bmi-blank/);
  ui.sources([chrome, { path: 'x', browser: 'Waterfox', profile: '', count: 2 }]);
  assert.match(ui.list(), /data:image\/svg\+xml,%3Csvg/);
  assert.match(ui.list(), /bmi-tile">W</, 'a browser without a logo shows its first letter');
  assert.match(ui.list(), /Google Chrome \(&lt;Home&gt;\)/);
  assert.match(ui.list(), /1 bookmark</);

  // What the row really runs, after the HTML parser decoded it.
  const click = ui.list().match(/onclick="(importBookmarks[^"]*)"/)[1]
    .replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');
  new Function('importBookmarks', click)(ui.importBookmarks);
  const asked = ['BookmarkImport', { path: chrome.path, name: 'Google Chrome (<Home>)' }];
  assert.deepEqual(ui.sent.at(-1), asked);
  assert.equal(ui.row(0).dataset.state, 'busy');
  assert.equal(ui.row(1).disabled, 'true');
  ui.importBookmarks('', 'Bookmarks file');
  assert.equal(ui.sent.length, 1, 'one import at a time');

  ui.bookmarksImported('success', 'Imported <1> bookmark.', 1);
  assert.equal(ui.row(0).dataset.state, 'done');
  assert.match(ui.row(0).detail.innerHTML, /1 added/);
  assert.equal(ui.row(1).disabled, 'false');
  assert.equal(ui.note.innerHTML, 'Imported &lt;1&gt; bookmark.');
  ui.importBookmarks(chrome.path, 'Chrome');
  assert.equal(ui.sent.length, 1, 'a finished browser is not imported again');
});

test('a failed or cancelled import can be tried again', () => {
  const ui = openWindow();
  ui.sources([]);
  assert.match(ui.list(), /No other browser/);
  ui.importBookmarks('', 'Bookmarks file');
  assert.deepEqual(ui.sent.at(-1), ['BookmarkImport', { name: 'that file' }]);
  assert.equal(ui.row(0).disabled, 'true');
  ui.bookmarksImported('cancelled', '', 0);
  assert.equal(ui.row(0).disabled, 'false');
  assert.equal(ui.row(0).dataset.state, '');
  ui.importBookmarks('', 'Bookmarks file');
  ui.bookmarksImported('error', 'No bookmarks in that file.', 0);
  assert.match(ui.note.className, /error/);
  ui.importBookmarks('', 'Bookmarks file');
  ui.bookmarksImported('success', 'Imported.', 0);
  assert.match(ui.row(0).detail.innerHTML, /Nothing new/);
  ui.importBookmarks('', 'Bookmarks file');
  assert.equal(ui.row(0).dataset.state, 'busy', 'another file can follow');
  ui.bookmarksImported('error', 'No bookmarks in that file.', 0);
  assert.equal(ui.row(0).disabled, 'false');
  assert.equal(ui.row(0).dataset.state, '');
});

test('the result is still shown when the window was closed, but not over the welcome screen', () => {
  const ui = openWindow();
  ui.sources([chrome]);
  ui.importBookmarks(chrome.path, 'Chrome');
  ui.closeBookmarkImport();
  ui.bookmarksImported('success', 'Imported.', 1);
  assert.deepEqual(ui.notices, [['Imported.', 'success']]);

  const welcome = openWindow({ welcome: true, bar: false });
  welcome.sources([chrome]);
  welcome.importBookmarks(chrome.path, 'Chrome');
  welcome.bookmarksImported('success', 'Imported.', 1);
  assert.deepEqual(welcome.notices, []);
  assert.match(welcome.note.innerHTML, /Show the bookmarks bar/);
});
