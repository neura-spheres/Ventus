const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync('src/ui/ubol-count.js', 'utf8');

async function read(tabs, badges) {
  let sent;
  const chrome = {
    tabs: {query: async () => tabs},
    action: {getBadgeText: async ({tabId}) => badges[tabId]},
  };
  const window = {ipc: {postMessage: message => { sent = JSON.parse(message); }}};
  vm.runInNewContext(source, {window, chrome});
  await window.countBlocked('t1', 'https://a.test/');
  assert.equal(sent.tab_id, 't1');
  return sent.count;
}
const tab = (id, url, lastAccessed = 0) => ({id, url, lastAccessed});

test('reads the count of the tab with this address', async () => {
  assert.equal(await read([tab(1, 'https://b.test/'), tab(2, 'https://a.test/')], {1: '9', 2: '1234'}), 1234);
});

test('an empty badge is zero, not unknown', async () => {
  assert.equal(await read([tab(2, 'https://a.test/')], {2: ''}), 0);
});

test('with the address open twice, the tab shown last wins', async () => {
  assert.equal(await read([tab(1, 'https://a.test/', 5), tab(2, 'https://a.test/', 9)], {1: '5', 2: '2'}), 2);
});

test('a load still waiting for its site is unknown, not the old page count', async () => {
  assert.equal(await read([{...tab(2, 'https://a.test/'), pendingUrl: 'https://b.test/'}], {2: '40'}), null);
});

test('a missing tab or missing permission is unknown', async () => {
  assert.equal(await read([], {}), null);
  assert.equal(await read([tab(2, 'https://a.test/')], {2: '<<declarativeNetRequestActionCount>>'}), null);
});

test('the toolbar reads a few times per page, and not on paused or internal pages', () => {
  const html = fs.readFileSync('src/ui/chrome.html', 'utf8');
  const start = html.indexOf('const blockedCounts = new Map();');
  const timers = new Set();
  const context = {
    window: {_lastNavLoading: true},
    state: {ad_blocker_active: true, active_tab_id: 't1', active_url: 'https://a.test/'},
    send: () => {}, setTimeout: callback => { timers.add(callback); return callback; }, clearTimeout: id => timers.delete(id),
  };
  vm.createContext(context);
  vm.runInContext(html.slice(start, html.indexOf('function renderAdBlockBtn()')), context);
  const run = code => vm.runInContext(code, context);
  run("blockedCounts.set('t1', 7); watchBlockedCount()");
  assert.equal(run("blockedCounts.has('t1')"), false, 'a new load clears the old number');
  assert.equal(timers.size, 4);
  run('watchBlockedCount()');
  assert.equal(timers.size, 4, 'an unchanged page adds no reads');
  context.window._lastNavLoading = false;
  run('watchBlockedCount()');
  assert.equal(timers.size, 4, 'a finished load restarts them');
  context.state.ad_blocker_site_excepted = true;
  run('watchBlockedCount()');
  assert.equal(timers.size, 0);
  assert.equal(run('blockedKey'), '');
});

test('a page whose uBOL was reloaded asks to be replaced, any other failure is an unknown count', async () => {
  const answer = async id => {
    let sent;
    const chrome = {runtime: {id}, tabs: {query: async () => { throw new Error('Extension context invalidated.'); }}};
    const window = {ipc: {postMessage: message => { sent = JSON.parse(message); }}};
    vm.runInNewContext(source, {window, chrome});
    await window.countBlocked('t1', 'https://a.test/');
    return sent;
  };
  assert.deepEqual(await answer(undefined), {gone: true});
  assert.deepEqual(await answer('nbdogepdfndabfhfhifgmlkkjjffnimb'), {tab_id: 't1', count: null});
});
