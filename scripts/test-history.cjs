const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

process.env.TZ = 'America/New_York';
const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
function part(from, to) {
  const start = html.indexOf(from);
  const end = html.indexOf(to, start);
  assert(start >= 0 && end > start, `chrome.html no longer holds ${from}`);
  return html.slice(start, end);
}
const source = [
  part('function parseIsoDate(v) {', 'function closeDateMenu()'),
  part('const HISTORY_RANGES = ', 'function historyScrollParent('),
  part('function historyFiltered() {', 'function setHistoryRange('),
  part('/** Deletes what `query` matches.', 'function historyRowMenu('),
].join('\n');

function page(view = {}, now = '2026-03-09T15:00:00') {
  const sent = [];
  const RealDate = Date;
  class FixedDate extends RealDate {
    constructor(...args) { super(...(args.length ? args : [new RealDate(now).getTime()])); }
    static now() { return new RealDate(now).getTime(); }
  }
  const ctx = vm.createContext({sent, Date: FixedDate, send: (cmd, data) => sent.push([cmd, JSON.parse(JSON.stringify(data))]),
    _historyMenu: null, clearHistoryPicks() {}, renderHistory() {}, syncHistoryTools() {}, setHistoryPanelPage() {}});
  vm.runInContext(source, ctx);
  const run = code => vm.runInContext(code, ctx);
  run(`historyView = readHistoryView(${JSON.stringify(view)})`);
  const answer = (items, more = {}) => {
    const [, asked] = sent.findLast(([cmd]) => cmd === 'GetHistoryPage');
    ctx.page = {reply: asked.reply, offset: asked.offset, items, total: 9999, visits: 9999, has_more: true, ...more};
    run('setHistoryPage(page)');
  };
  return {run, sent, answer};
}
const at = text => new Date(text).getTime();
const rows = (from, count) => Array.from({length: count}, (_, i) => ({id: from + i, url: `https://a.test/${from + i}`, visited_at: 0, visits: 1}));

test('dates start and end at midnight, also when a day has 23 hours', () => {
  const span = view => ({...page(view).run('historySpan(historyView)')});
  assert.deepEqual(span({}), {start: null, end: null});
  assert.deepEqual(span({range: 'today'}), {start: at('2026-03-09T00:00'), end: null});
  // The clocks went forward on March 8.
  assert.deepEqual(span({range: 'yesterday'}), {start: at('2026-03-08T00:00'), end: at('2026-03-09T00:00')});
  assert.equal(span({range: 'yesterday'}).end - span({range: 'yesterday'}).start, 23 * 3600000);
  const dates = {start: at('2026-03-01T00:00'), end: at('2026-03-06T00:00')};
  assert.deepEqual(span({range: 'custom', from: '2026-03-01', to: '2026-03-05'}), dates);
  assert.deepEqual(span({range: 'custom', from: '2026-03-05', to: '2026-03-01'}), dates);
  assert.deepEqual(span({range: 'custom', to: '2026-03-05'}), {start: null, end: dates.end});
});

test('saved filters that make no sense fall back alone', () => {
  const view = page({range: 'decade', from: '2026-02-31', device: 7, site: 'a.test', sort: 'x'}).run('historyView');
  assert.deepEqual({...view}, {range: '', from: '', to: '', device: null, site: 'a.test', sort: ''});
});

test('loading more ends although every row was already here', () => {
  const {run, sent, answer} = page();
  run('loadHistoryPage(true)');
  answer(rows(0, 100));
  const offsets = [];
  for (let i = 0; i < 3; i++) {
    run('loadHistoryPage(false)');
    offsets.push(sent.at(-1)[1].offset);
    answer(rows(0, 100));
  }
  assert.deepEqual(offsets, [100, 200, 300]);
  assert.equal(run('historyItems.length'), 100);
  run('loadHistoryPage(false)');
  answer([], {has_more: true});
  assert.equal(run('historyHasMore'), false);
});

test('an answer to an older question is ignored', () => {
  const {run, sent} = page();
  run('loadHistoryPage(true); loadHistoryPage(true)');
  const old = sent[0][1].reply;
  run(`setHistoryPage({reply: '${old}', offset: 0, items: [{id: 1}], total: 1, visits: 1})`);
  assert.equal(run('historyItems.length'), 0);
  assert.equal(run('historyLoading'), true);
});

test('an answer from before a removal does not bring the rows back', () => {
  const {run, sent, answer} = page();
  run('loadHistoryPage(true)');
  answer(rows(0, 100));
  run('loadHistoryPage(false)');
  const late = sent.at(-1)[1].reply;
  run('removeHistory([historyItems[0]])');
  const again = sent.at(-1)[1];
  assert.equal(again.offset, 0);
  assert.notEqual(again.reply, late);
  run(`setHistoryPage({reply: '${late}', offset: 100, items: [{id: 0}], total: 200, visits: 200})`);
  assert.equal(run('historyItems.length'), 99);
  // The list keeps its place and goes on from there.
  run('loadHistoryPage(false)');
  assert.equal(sent.at(-1)[1].offset, 99);

  // The count for the first of two removals can come last.
  answer(rows(1, 100));
  run('removeHistory([historyItems[0]])');
  const first = sent.at(-1)[1].reply;
  run('removeHistory([historyItems[0]])');
  const choices = visits => `devices: [{id: 'ph', visits: ${visits}}], sites: []`;
  run(`setHistoryPage({reply: '${sent.at(-1)[1].reply}', items: [], total: 97, visits: 97, ${choices(0)}})`);
  run(`setHistoryPage({reply: '${first}', items: [], total: 98, visits: 98, ${choices(1)}})`);
  assert.equal(run('historyTotal'), 97);
  assert.equal(run('historyDevices[0].visits'), 0);

  // The rows still answer the old filters, so a removal would hit something else.
  run("historyView = readHistoryView({sort: 'visits'})");
  const before = sent.length;
  run('removeHistory([historyItems[0]])');
  assert.equal(sent.length, before);
});

test('a visit without a known device is not given one', () => {
  const {run} = page();
  run("historyDevices = [{id: 'here', this: true}, {id: 'phone', name: 'Pixel'}, {id: ''}]");
  const name = id => run(`historyDeviceName('${id}')`);
  assert.deepEqual(['here', 'phone', '', 'a12345bc'].map(name), ['This computer', 'Pixel', 'Source not recorded', 'Device a12345']);
});

test('history that cannot be read is not shown as empty', () => {
  const {run, sent, answer} = page();
  run('loadHistoryPage(true)');
  answer([], {error: true});
  assert.equal(run('historyFailed'), 'all');
  run('loadHistoryPage(true)');
  answer(rows(0, 100), {total: 250});
  assert.equal(run('historyFailed'), '');
  run('loadHistoryPage(false)');
  answer([], {error: true, total: 0});
  assert.deepEqual([run('historyFailed'), run('historyItems.length'), run('historyTotal')], ['more', 100, 250]);
  // Trying again asks for the same rows. Only the first rows come with a count.
  run('loadHistoryPage(false)');
  assert.equal(sent.at(-1)[1].offset, 100);
  answer(rows(100, 50), {total: 0, has_more: false});
  assert.deepEqual([run('historyItems.length'), run('historyTotal'), run('historyHasMore')], [150, 250, false]);
});

test('removing takes exactly what is shown', () => {
  const deleted = ({sent}) => sent.find(([cmd]) => cmd === 'DeleteMatchingHistory')[1].query;
  const plain = page({site: 'a.test'});
  plain.run('loadHistoryPage(true)');
  plain.answer(rows(1, 3));
  plain.run('removeHistory([historyItems[1]])');
  assert.deepEqual(deleted(plain), {ids: [2]});
  assert.equal(plain.run('historyOffset'), 2);

  // A row stands for every visit that the filters let through.
  const visits = page({sort: 'visits', device: 'phone'});
  visits.run('loadHistoryPage(true)');
  visits.answer(rows(1, 3));
  visits.run('removeHistory([historyItems[0]])');
  assert.deepEqual(deleted(visits).urls, ['https://a.test/1']);
  assert.equal(deleted(visits).view.device, 'phone');

  // "Remove" on a day keeps to the filters too.
  const day = page({device: 'phone', range: 'week'});
  day.run('loadHistoryPage(true)');
  day.answer(rows(1, 3));
  day.run(`clearHistoryDay(${at('2026-03-08T12:00')})`);
  assert.equal(deleted(day).start, at('2026-03-08T00:00'));
  assert.equal(deleted(day).end, at('2026-03-09T00:00'));
  assert.equal(deleted(day).view.device, 'phone');
});
