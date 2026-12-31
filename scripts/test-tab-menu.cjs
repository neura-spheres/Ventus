const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');

const html = readFileSync(join(__dirname, '../src/ui/chrome.html'), 'utf8').replace(/\r\n/g, '\n');
const from = html.indexOf('let _ctxActions = [];');
const source = html.slice(from, html.indexOf('\nfunction wsContextMenu', from));

function openMenu(url, incognito = false) {
  const sent = [];
  let items, shown = 0;
  const ui = new Function('state', 'isIncognitoWorkspace', 'send', 'show', `${source}
    function showContextMenu(x, y, items) { _ctxActions = []; show(items); }
    return {tabContextMenu, setWebShortcut, close() { _ctxActions = []; }};`)(
    { active_workspace_id: 'w', tabs: [{ id: 't', workspace_id: 'w', url }] },
    () => incognito,
    (...args) => sent.push(args),
    list => { items = list; shown++; },
  );
  const open = () => ui.tabContextMenu({ preventDefault() {}, stopPropagation() {}, clientX: 0, clientY: 0 }, 't');
  open();
  return { ...ui, open, sent, shown: () => shown, item: () => items.find(i => /desktop shortcut/.test(i.label)) };
}

const page = 'https://web.whatsapp.com/';

test('only foreground links dismiss open overlays before switching tabs', () => {
  const start = html.indexOf('function openLinkInNewTab(');
  const helper = html.slice(start, html.indexOf('\n}', start) + 2);
  const calls = [];
  const open = new Function('document', '_fmPanels', 'closeFolderModal', 'closeHistoryPanel',
    'closeSettings', 'send', helper + '\nreturn openLinkInNewTab;')(
    {getElementById: () => ({classList: {contains: () => true}})}, [{}],
    () => calls.push('folder'), () => calls.push('history'), () => calls.push('settings'),
    (...args) => calls.push(args));
  open(page);
  open(page, true);
  assert.deepEqual(calls, [
    ['OpenLinkInNewTab', {url: page, foreground: false}],
    'folder', 'history', 'settings',
    ['OpenLinkInNewTab', {url: page, foreground: true}],
  ]);
});

test('a website tab can become a desktop shortcut', () => {
  const menu = openMenu(page);
  assert.deepEqual(menu.sent.pop(), ['WebShortcut', { tab_id: 't', action: 'check' }]);
  assert.equal(menu.item().label, 'Create desktop shortcut');
  menu.item().action();
  assert.deepEqual(menu.sent.pop(), ['WebShortcut', { tab_id: 't', action: 'create' }]);
});

test('a page that has a shortcut offers to remove it instead', () => {
  const menu = openMenu(page);
  menu.setWebShortcut(page, true);
  assert.equal(menu.item().label, 'Remove desktop shortcut');
  menu.item().action();
  assert.deepEqual(menu.sent.pop(), ['WebShortcut', { tab_id: 't', action: 'remove' }]);

  // The same answer again redraws nothing, or the check would repeat forever.
  const shown = menu.shown();
  menu.setWebShortcut(page, true);
  assert.equal(menu.shown(), shown);

  // Deleted by hand: right again as soon as the answer comes.
  menu.setWebShortcut(page, false);
  assert.equal(menu.item().label, 'Create desktop shortcut');
});

test('a late answer never reopens a closed menu', () => {
  const menu = openMenu(page);
  menu.close();
  menu.setWebShortcut(page, true);
  assert.equal(menu.shown(), 1);
  menu.open();
  assert.equal(menu.item().label, 'Remove desktop shortcut');
});

test('Incognito and pages that are not websites offer no desktop shortcut', () => {
  assert.equal(openMenu(page, true).item(), undefined);
  for (const url of ['neura://newtab', 'about:blank', 'file:///C:/a.pdf', 'data:text/html,x', 'blob:https://a.test/1']) {
    assert.equal(openMenu(url).item(), undefined, url);
  }
});
