const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');

const html = readFileSync(join(__dirname, '../src/ui/chrome.html'), 'utf8').replace(/\r\n/g, '\n');
const from = html.indexOf('function tabContextMenu');
const source = html.slice(from, html.indexOf('\nfunction wsContextMenu', from));

function menuFor(url, incognito = false) {
  const sent = [];
  let items;
  new Function('state', 'isIncognitoWorkspace', 'send', 'showContextMenu', `${source}; return tabContextMenu;`)(
    { active_workspace_id: 'w', tabs: [{ id: 't', workspace_id: 'w', url }] },
    () => incognito,
    (...args) => sent.push(args),
    (x, y, list) => { items = list; },
  )({ preventDefault() {}, stopPropagation() {}, clientX: 0, clientY: 0 }, 't');
  return { item: items.find(i => i.label === 'Create desktop shortcut'), sent };
}

test('a website tab can become a desktop shortcut', () => {
  const { item, sent } = menuFor('https://web.whatsapp.com/');
  item.action();
  assert.deepEqual(sent, [['CreateWebShortcut', { tab_id: 't' }]]);
});

test('Incognito and pages that are not websites offer no desktop shortcut', () => {
  assert.equal(menuFor('https://web.whatsapp.com/', true).item, undefined);
  for (const url of ['neura://newtab', 'about:blank', 'file:///C:/a.pdf', 'data:text/html,x', 'blob:https://a.test/1']) {
    assert.equal(menuFor(url).item, undefined, url);
  }
});
