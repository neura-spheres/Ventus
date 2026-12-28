const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');

const rust = fs.readFileSync(path.join(__dirname, '../src/runtime/scripts.rs'), 'utf8')
  .replace(/\r\n/g, '\n');
const notificationStart = rust.indexOf('  (() => {\n    const Native = window.Notification;');
const responseStart = rust.indexOf("  (() => {\n    if (location.origin !== 'https://chatgpt.com') return;");
const findStart = rust.indexOf('  const findApi =');
assert(notificationStart >= 0 && responseStart > notificationStart && findStart > responseStart);

test('site notifications relay silent mode and still route toast clicks to the page', () => {
  const messages = [];
  const window = { Notification: function Notification() {}, focus: () => {} };
  vm.runInNewContext(rust.slice(notificationStart, rust.indexOf('  // Shared across mediaSession', notificationStart)), {
    window, location: { href: 'https://example.test/' }, URL,
    post: message => messages.push(message), setTimeout: () => {},
  });
  const alert = new window.Notification('New message', { silent: true });
  const regular = new window.Notification('Another message');
  assert(alert.silent && !regular.silent);
  assert.deepEqual(messages.map(({ silent }) => silent), [true, false]);
  let clicked = false;
  alert.onclick = () => { clicked = true; };
  window.__neuraNotifClick(messages[0].id);
  assert(clicked);
});

function chatgpt({ origin = 'https://chatgpt.com', pathname = '/c/one' } = {}) {
  const messages = [];
  const timers = [];
  const location = { origin, pathname };
  let notifyMutation;
  let click;
  let id = 'prior-answer';
  let generating = false;
  let now = 1;
  const document = {
    querySelector: () => generating,
    querySelectorAll: () => id ? [{
      getClientRects: () => [{}],
      closest: () => ({ querySelector: () => ({ getAttribute: () => id }) }),
    }] : [],
    addEventListener: (_, callback) => { click = callback; },
  };
  vm.runInNewContext(rust.slice(responseStart, findStart), {
    document, location, Date: { now: () => now },
    MutationObserver: class { constructor(callback) { notifyMutation = callback; } observe() {} },
    post: message => messages.push(message.cmd), setTimeout: callback => timers.push(callback),
  });
  return {
    messages,
    update(nextId, inProgress, path = pathname, elapsed = 150) {
      id = nextId;
      generating = inProgress;
      location.pathname = path;
      now += elapsed;
      notifyMutation?.();
      timers.splice(0).forEach(callback => callback());
    },
    stop: () => click({ target: { closest: () => true } }),
  };
}

test('a new completed reply signals once, even if its action bar arrives after streaming stops', () => {
  const chat = chatgpt();
  assert.deepEqual(chat.messages, []);
  chat.update('prior-answer', true);
  chat.update('prior-answer', false);
  assert.deepEqual(chat.messages, []);
  chat.update('new-answer', false);
  chat.update('new-answer', false);
  assert.deepEqual(chat.messages, ['chatgpt_response_ready']);
});

test('a new chat can acquire a conversation URL while it is generating', () => {
  const chat = chatgpt({ pathname: '/' });
  chat.update(null, true, '/');
  chat.update(null, true, '/c/new');
  chat.update('first-answer', false, '/c/new');
  assert.deepEqual(chat.messages, ['chatgpt_response_ready']);
});

test('stopped replies, other conversations, and expired observations stay quiet', () => {
  const stopped = chatgpt();
  stopped.update('prior-answer', true);
  stopped.stop();
  stopped.update('partial-answer', false);
  assert.deepEqual(stopped.messages, []);

  const switched = chatgpt();
  switched.update('prior-answer', true);
  switched.update('different-answer', false, '/c/two');
  assert.deepEqual(switched.messages, []);

  const expired = chatgpt();
  expired.update('prior-answer', true);
  expired.update('prior-answer', false);
  expired.update('late-answer', false, '/c/one', 8100);
  assert.deepEqual(expired.messages, []);
});

test('the completion observer does not run on unrelated origins', () => {
  const chat = chatgpt({ origin: 'https://example.test' });
  chat.update('prior-answer', true);
  chat.update('new-answer', false);
  assert.deepEqual(chat.messages, []);
});
