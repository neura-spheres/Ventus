const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { webcrypto } = require('node:crypto');
const { test } = require('node:test');
const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const contentScript = fs.readFileSync(path.join(__dirname, '../src/runtime/scripts.rs'), 'utf8');

function pageContextMenu() {
  const messages = [];
  const pending = [];
  const window = new EventTarget();
  const document = new EventTarget();
  document.elementsFromPoint = () => [];
  const start = contentScript.indexOf('  const contextTextField =');
  const end = contentScript.indexOf('  // Audio/video playback detection', start);
  assert(start >= 0 && end > start);
  vm.runInNewContext(contentScript.slice(start, end), {
    window, document, crypto: webcrypto,
    location: { href: 'https://example.test/' },
    history: { length: 1 },
    post: message => messages.push(message),
    setTimeout: callback => pending.push(callback),
  });
  return { window, document, messages, flush: () => pending.splice(0).forEach(callback => callback()) };
}

function trusted(init) {
  return Object.defineProperty(new Event('contextmenu', { cancelable: true, ...init }), 'isTrusted', { value: true });
}

function rightClick(page, target) {
  const event = trusted();
  event.composedPath = () => event.eventPhase === Event.NONE ? [] : [target];
  page.window.dispatchEvent(event);
}

test('only preventDefault keeps the context menu closed, as in other browsers', () => {
  const opened = (stop, event = trusted()) => {
    const menu = pageContextMenu();
    menu.window.addEventListener('contextmenu', stop);
    menu.window.dispatchEvent(event);
    menu.flush();
    return menu.messages.length;
  };
  assert.equal(opened(event => event.preventDefault()), 0);
  assert.equal(opened(event => event.stopImmediatePropagation()), 1);
  assert.equal(opened(() => {}, new Event('contextmenu')), 0, 'a page cannot open it');
  assert.match(contentScript, /__neuraPostContextMenu\(e, target\);\s*\}, 0\);\s*\}, true\);/, 'capture');
});

test('the window-level fallback keeps the clicked image after the event ends', () => {
  const menu = pageContextMenu();
  const image = { nodeType: 1, tagName: 'IMG', src: 'https://example.test/image.png' };
  rightClick(menu, image);
  assert.deepEqual(menu.messages, []);
  menu.flush();
  assert.equal(menu.messages.length, 1);
  assert.equal(menu.messages[0].image_src, image.src);
  assert.equal(menu.window.__ventusInspectTarget, image);
});

function textField(type, readOnly = false) {
  const root = { activeElement: null };
  return {
    nodeType: 1, type, readOnly, isConnected: true,
    selectionStart: 2, selectionEnd: 7, selectionDirection: 'backward',
    closest(selector) { return selector === 'input,textarea' ? this : null; },
    matches: () => false,
    getRootNode: () => root,
    focus() { root.activeElement = this; },
    setSelectionRange(start, end, direction) {
      Object.assign(this, { selectionStart: start, selectionEnd: end, selectionDirection: direction });
    },
  };
}

test('text edit restores the clicked field selection and consumes its menu ID', () => {
  const page = pageContextMenu();
  const field = textField('text');
  rightClick(page, field);
  page.flush();
  const { editor, selected_text } = page.messages[0];
  assert(editor.writable && editor.canCopy);
  assert.equal(selected_text, '');
  const other = textField('text');
  field.getRootNode().activeElement = other;
  field.setSelectionRange(0, 0, 'none');
  assert(!page.window.__neuraPrepareTextEdit('stale-id', 'paste'));
  assert.equal(field.getRootNode().activeElement, other);
  assert(page.window.__neuraPrepareTextEdit(editor.id, 'paste'));
  assert.equal(field.getRootNode().activeElement, field);
  assert.deepEqual([field.selectionStart, field.selectionEnd, field.selectionDirection], [2, 7, 'backward']);
  assert(!page.window.__neuraPrepareTextEdit(editor.id, 'paste'));
});

test('password selections are hidden and read-only fields cannot be edited', () => {
  const page = pageContextMenu();
  rightClick(page, textField('password'));
  rightClick(page, textField('text', true));
  page.flush();
  const [password, readOnly] = page.messages.map(message => message.editor);
  assert(password.writable && !password.canCopy);
  assert(!readOnly.writable && readOnly.canCopy);
  assert(!page.window.__neuraPrepareTextEdit(readOnly.id, 'paste'));
});

function menu() {
  let open = true;
  const messages = [];
  const element = { classList: {
    contains: () => open,
    remove: () => { open = false; },
  } };
  const context = vm.createContext({
    __ctxData: { tabId: 'clicked-tab' },
    document: { getElementById: () => element },
    clearChromeOverlay: () => {},
    send: (command, data) => messages.push({ command, data }),
  });
  const actions = html.slice(html.indexOf('function ctxMedia('), html.indexOf('function showBrowserContextMenu('));
  const close = html.slice(html.indexOf('function closeContextMenu('), html.indexOf('function isSelectableAiTarget('));
  vm.runInContext(actions + close, context);
  return { messages, run: code => vm.runInContext(code, context), isOpen: () => open };
}

test('Inspect dispatches the captured tab after closing the menu', () => {
  const m = menu();
  m.run('ctxAction("inspect")');
  assert.equal(m.isOpen(), false);
  assert.deepEqual(m.messages.map(message => message.command), ['CloseContextMenu', 'InspectElement']);
  assert.equal(m.messages[1].data.tab_id, 'clicked-tab');
});

test('normal context actions dismiss the native menu before acting', () => {
  const m = menu();
  m.run('ctxAction("devtools")');
  assert.equal(m.isOpen(), false);
  assert.deepEqual(m.messages.map(message => message.command), ['CloseContextMenu', 'OpenDevtools']);
});

test('Copy image retains the captured image URL after dismissing the menu', () => {
  const m = menu();
  m.run('__ctxData.imageSrc = "blob:https://example.test/image"; ctxAction("copy_image")');
  assert.equal(m.isOpen(), false);
  assert.equal(m.messages.length, 1);
  assert.equal(m.messages[0].command, 'CopyImage');
  assert.equal(m.messages[0].data.url, 'blob:https://example.test/image');
});

test('Download and quality items follow what the page found', () => {
  const start = html.indexOf('function ctxMedia('), end = html.indexOf('function ctxAction(');
  const show = html.slice(html.indexOf('function showBrowserContextMenu('), html.indexOf('function closeContextMenu('));
  const labels = (media, incognito = false) => {
    const element = { style: {}, classList: { add() {} } };
    const noop = () => {};
    new Function('closeMoreMenu', 'closeDownloadPanel', 'closeHistoryPanel', 'document', 'window', 'escHtml',
      'isIncognitoWorkspace', 'requestAnimationFrame', 'data', 'var __ctxData;' + html.slice(start, end) + show + 'showBrowserContextMenu(data)')(
      noop, noop, noop, { getElementById: () => element }, {}, s => s, () => incognito, noop, { media });
    return [...element.innerHTML.matchAll(/>([^<>]+)</g)].map(m => m[1]).filter(s => /Download|quality/.test(s));
  };
  assert.deepEqual(labels(undefined), []);
  assert.deepEqual(labels([]), []);
  assert.deepEqual(labels([{ kind: 'Audio', stream: false }]), ['Download audio']);
  assert.deepEqual(labels([{ kind: 'Image' }, { kind: 'Video', stream: true }]), ['Download image', 'Download video', 'Choose quality…']);
  assert.deepEqual(labels([{ kind: 'Video', stream: true }], true), ['Download video']);
});

test('Download uses the media captured by the context menu', () => {
  const m = menu();
  m.run('beginMediaDownload = c => send("DownloadMedia", c); __ctxData.media = [{token: 4, kind: "Image"}, {token: 9, kind: "Video"}]; ctxAction("download_player")');
  assert.equal(m.isOpen(), false);
  assert.deepEqual({ ...m.messages[1].data }, { tab_id: 'clicked-tab', token: 9 });
});

test('Paste uses the field and tab captured by the context menu', () => {
  const m = menu();
  m.run('__ctxData.editor = { id: "clicked-field" }; ctxAction("paste");');
  assert.equal(m.isOpen(), false);
  assert.deepEqual(m.messages.map(message => message.command), ['CloseContextMenu', 'EditPageText']);
  assert.deepEqual({ ...m.messages[1].data }, { tab_id: 'clicked-tab', editor_id: 'clicked-field', action: 'paste' });
});

test('repeated dismissal closes the native menu once without sending page commands', () => {
  const m = menu();
  m.run('closeContextMenu(); closeContextMenu();');
  assert.equal(m.isOpen(), false);
  assert.deepEqual(m.messages.map(message => message.command), ['CloseContextMenu']);
});

for (const [key, shiftKey, expected] of [['F12', false, 'OpenDevtools'], ['I', true, 'OpenDevtools'], ['C', true, 'InspectPicker']]) {
  test(`${key} developer shortcut is handled by chrome`, () => {
    const messages = [];
    let handler;
    let prevented = false;
    const context = vm.createContext({
      document: { addEventListener: (_, fn) => { handler = fn; } },
      send: command => messages.push(command),
    });
    const section = html.indexOf('// KEYBOARD SHORTCUTS');
    const start = html.indexOf("document.addEventListener('keydown'", section);
    const end = html.indexOf("window.addEventListener('resize'", start);
    assert(section >= 0 && start >= 0 && end > start);
    vm.runInContext(html.slice(start, end), context);
    handler({ key, ctrlKey: shiftKey, shiftKey, preventDefault: () => { prevented = true; } });
    assert(prevented);
    assert.deepEqual(messages, [expected]);
  });
}
