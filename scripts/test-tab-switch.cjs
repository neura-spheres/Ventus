const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8').replace(/\r\n/g, '\n');
const cut = (from, to) => {
  const start = html.indexOf(from);
  assert.notEqual(start, -1, `missing marker: ${from}`);
  const end = html.indexOf(to, start);
  assert.notEqual(end, -1, `missing end marker: ${to}`);
  return html.slice(start, end);
};

function makeUi(initialActive) {
  const tabIds = ['a', 'b', 'c'];
  const sent = [];
  const items = tabIds.map((id) => {
    const el = { dataset: { reorderId: id }, active: id === initialActive };
    el.classList = { toggle: (_, on) => { el.active = on; } };
    return el;
  });

  const document = {
    querySelectorAll: () => items,
  };
  const state = {
    active_workspace_id: 'ws1',
    active_tab_id: initialActive,
    tabs: tabIds.map((id) => ({ id, workspace_id: 'ws1' })),
  };
  const send = (cmd, data) => sent.push({ cmd, ...data });

  const snippet = cut('// ACTIONS', '// ── Workspace page-slide animation state');
  const api = new Function('document', 'state', 'send', `
    ${snippet}
    return {
      switchTab,
      pending: () => pendingTabSwitches,
      activeTabForUi,
      reconcilePendingTabSwitch,
    };
  `)(document, state, send);

  return {
    state,
    sent,
    click: (id) => api.switchTab(id),
    activeDom: () => items.filter((el) => el.active).map((el) => el.dataset.reorderId),
    activeUi: () => api.activeTabForUi(),
    pending: () => api.pending(),
    applyState: (patch) => {
      const prevWs = state.active_workspace_id;
      Object.assign(state, patch);
      const wsChanged = state.active_workspace_id !== prevWs;
      api.reconcilePendingTabSwitch(wsChanged);
      const active = api.activeTabForUi();
      items.forEach((el) => { el.active = el.dataset.reorderId === active; });
    },
  };
}

test('rapid click-back A -> B -> A before Rust replies sends both switches and highlights A', () => {
  const ui = makeUi('a');
  ui.click('b');
  ui.click('a');

  assert.deepEqual(ui.sent, [
    { cmd: 'SwitchTab', id: 'b' },
    { cmd: 'SwitchTab', id: 'a' },
  ]);
  assert.deepEqual(ui.activeDom(), ['a']);
  assert.equal(ui.activeUi(), 'a');

  // Rust processes SwitchTab(b) then SwitchTab(a); UI stays on A without flickering back to B.
  ui.applyState({ active_tab_id: 'b' });
  assert.deepEqual(ui.activeDom(), ['a']);
  ui.applyState({ active_tab_id: 'a' });
  assert.deepEqual(ui.activeDom(), ['a']);
});

test('duplicate click on the same pending tab does not resend SwitchTab', () => {
  const ui = makeUi('a');
  ui.click('b');
  ui.click('b');

  assert.deepEqual(ui.sent, [{ cmd: 'SwitchTab', id: 'b' }]);
});

test('unrelated setState before SwitchTab lands preserves pending highlight and click-back target', () => {
  const ui = makeUi('a');
  ui.click('b');
  ui.click('a');

  // Background update arrives while Rust still reports active_tab_id = 'a'.
  ui.applyState({ active_tab_id: 'a' });
  assert.equal(ui.activeUi(), 'a');

  // Now B arrives, then user clicks B again before A arrives.
  ui.applyState({ active_tab_id: 'b' });
  assert.equal(ui.activeUi(), 'a');
  ui.click('b');
  assert.deepEqual(ui.sent, [
    { cmd: 'SwitchTab', id: 'b' },
    { cmd: 'SwitchTab', id: 'a' },
    { cmd: 'SwitchTab', id: 'b' },
  ]);
});

test('closing a pending tab or switching workspace clears stale pending switches', () => {
  const ui = makeUi('a');
  ui.click('b');
  ui.click('a');

  // Tab B was closed before Rust handled SwitchTab(b).
  ui.applyState({
    active_tab_id: 'a',
    tabs: [{ id: 'a', workspace_id: 'ws1' }, { id: 'c', workspace_id: 'ws1' }],
  });
  assert.equal(ui.activeUi(), 'a');
  ui.click('c');
  assert.deepEqual(ui.sent.at(-1), { cmd: 'SwitchTab', id: 'c' });

  // Workspace switch clears pending queue from the old workspace.
  ui.applyState({
    active_workspace_id: 'ws2',
    active_tab_id: 'd',
    tabs: [{ id: 'd', workspace_id: 'ws2' }],
  });
  assert.equal(ui.activeUi(), 'd');
});

test('a tab closed between two clicks on the same tab does not leave the highlight stuck', () => {
  const ui = makeUi('c');
  ui.click('a');
  ui.click('b');
  ui.click('a');
  const tabs = ['a', 'c'].map((id) => ({ id, workspace_id: 'ws1' }));
  ui.applyState({ tabs });
  // Rust ignores the closed B and answers both clicks on A.
  ui.applyState({ active_tab_id: 'a' });
  ui.applyState({ active_tab_id: 'a' });
  // Later the tab changes without a click, for example with Ctrl+Tab.
  ui.applyState({ active_tab_id: 'c' });
  assert.equal(ui.activeUi(), 'c');
});

test('choosing a tab that already closed keeps the current highlight', () => {
  const ui = makeUi('a');
  ui.click('gone');
  assert.deepEqual(ui.activeDom(), ['a']);
  assert.deepEqual(ui.sent, []);
});

test('Ctrl+W right after a click closes the clicked tab', () => {
  const ui = makeUi('a');
  ui.click('b');
  const sent = [];
  let onKey;
  const keys = cut("document.addEventListener('keydown', e => {\n  const ctrl", '\n});') + '\n});';
  new Function('document', 'state', 'send', 'activeTabForUi', keys)(
    { addEventListener: (_, fn) => { onKey = fn; } }, ui.state, (cmd, data) => sent.push({ cmd, ...data }), ui.activeUi);
  onKey({ ctrlKey: true, key: 'w', preventDefault() {} });
  assert.deepEqual(sent, [{ cmd: 'CloseTab', id: 'b' }]);
});

test('switching tabs keeps a permission prompt, clicking the active tab dismisses it', () => {
  const head = cut('function closeChromePopovers(target) {', "  if (inside('.vsel-menu')") + '}';
  const press = (ui, id) => {
    let dismissed = false;
    const target = { closest: (s) => (s.startsWith('.tab-item') ? { dataset: { reorderId: id } } : null) };
    new Function('state', 'pendingTabSwitches', 'permActive', 'decidePermission', `${head}; return closeChromePopovers;`)(
      ui.state, ui.pending(), true, () => { dismissed = true; })(target);
    return dismissed;
  };
  const ui = makeUi('a');
  assert.equal(press(ui, 'a'), true);
  assert.equal(press(ui, 'b'), false);
  ui.click('b');
  // Rust has not answered yet, so the prompt on screen still belongs to A.
  assert.equal(press(ui, 'a'), false, 'quick click back');
  assert.equal(press(ui, 'b'), false, 'double-click');
});
