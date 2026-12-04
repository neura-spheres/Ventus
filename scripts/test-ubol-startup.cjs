const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync('src/ui/ubol-ready.js', 'utf8');
const antiFraud = JSON.parse(fs.readFileSync('src/ui/antifraud.json', 'utf8'));

function probe({config, scripts, rulesets = ['ublock-filters'], fail = false, none = [], sites = [], dynamic = []}) {
  const messages = [], timers = [], modes = [];
  let start;
  const window = {
    addEventListener: (_, handler) => { start = handler; },
    ipc: {postMessage: message => messages.push(JSON.parse(message))},
  };
  const chrome = {
    runtime: {sendMessage: async message => {
      if (fail) throw Error('Worker starting');
      if (message.what === 'getFilteringModeDetails') return {none};
      if (message.what === 'setFilteringMode') return modes.push([message.hostname, message.level]);
      return await config;
    }},
    scripting: {getRegisteredContentScripts: async () => scripts},
    declarativeNetRequest: {
      getEnabledRulesets: async () => rulesets,
      getDynamicRules: async () => dynamic,
      updateDynamicRules: async ({removeRuleIds, addRules}) => {
        dynamic = [...dynamic.filter(rule => !removeRuleIds.includes(rule.id)), ...addRules];
      },
    },
  };
  const code = source.replace('__UBOL_SITES__', JSON.stringify(sites)).replace('__ANTI_FRAUD__', JSON.stringify(antiFraud));
  vm.runInNewContext(code, {window, chrome, setTimeout: callback => timers.push(callback)});
  return {start, messages, timers, modes, dynamic: () => dynamic};
}

const config = {hasOmnipotence: true, defaultFilteringMode: 2};
const scripts = [{id: 'scriptlets-main', runAt: 'document_start'}];

test('the first page waits for the worker startup promise', async () => {
  let resolve;
  const pending = new Promise(done => { resolve = done; });
  const p = probe({config: pending, scripts});
  const done = p.start();
  await Promise.resolve();
  assert.deepEqual(p.messages, []);
  resolve(config);
  await done;
  assert.deepEqual(p.messages.map(message => message.ready), [true]);
});

test('an enabled extension without registered scriptlets is not ready', async () => {
  for (const registered of [[], [{id: 'ublock-filters.main', runAt: 'document_start'}]]) {
    const p = probe({config, scripts: registered});
    await p.start();
    assert.deepEqual(p.messages.map(message => message.ready), [false]);
  }
});

test('basic mode and missing network rules do not report full protection', async () => {
  for (const options of [{config: {...config, defaultFilteringMode: 1}, scripts}, {config, scripts, rulesets: []}]) {
    const p = probe(options);
    await p.start();
    assert.deepEqual(p.messages.map(message => message.ready), [false]);
  }
});

test('excepted sites are switched off and removed exceptions switched back on', async () => {
  const p = probe({config, scripts, none: ['old.test'], sites: ['new.test']});
  await p.start();
  assert.deepEqual(p.modes, [['old.test', 2], ['new.test', 0]]);
  assert.deepEqual(p.messages.map(message => message.ready), [true]);
});

test('a worker that is still starting is retried without releasing navigation', async () => {
  const p = probe({config, scripts, fail: true});
  await p.start();
  assert.deepEqual(p.messages, []);
  assert.equal(p.timers.length, 1);
});

test('anti-fraud services get allow rules and stale Ventus rules are replaced', async () => {
  const user = {id: 9000001, priority: 1, action: {type: 'block'}, condition: {urlFilter: 'x'}};
  const p = probe({config, scripts, dynamic: [{id: 7999999, action: {type: 'allow'}, condition: {}}, user]});
  await p.start();
  const rules = p.dynamic();
  const ours = rules.filter(rule => rule.id >= 7000000 && rule.id < 8000000);
  assert.equal(p.messages[0].ventusRules, ours.length);
  assert.ok(rules.includes(user));
  assert.ok(!rules.some(rule => rule.id === 7999999));
  assert.equal(new Set(ours.map(rule => rule.id)).size, ours.length);
  assert.ok(ours.every(rule => rule.priority === 100 && rule.action.type === 'allow'));
  const domains = ours.flatMap(rule => rule.condition.requestDomains || []);
  assert.ok(['hcaptcha.com', 'sift.com', 'datadome.co'].every(domain => domains.includes(domain)));
  for (const {urlFilter} of antiFraud.proxies) assert.ok(ours.some(rule => rule.condition.urlFilter === urlFilter));
  assert.ok(ours.some(rule => rule.condition.regexFilter && rule.condition.domainType === 'firstParty'));
});

test('first-party sensor paths match HUMAN sensors only', () => {
  const sensor = new RegExp(antiFraud.sensor_paths[0], 'i');
  for (const url of ['https://www.walmart.com/px/PXu6b0qd2S/init.js', 'https://www.alaskaair.com/alxmt4ma/init.js',
    'https://brownsshoes.com/iz/2tcs0qig/init.js', 'https://shop.test/abcd1234/xhr/api/v2/collector']) {
    assert.ok(sensor.test(url), url);
  }
  for (const url of ['https://site.test/htdocs/js/admiral/init.js', 'https://rfk.dsw.com/api/init/1/init.js',
    'https://site.test/static/init.js', 'https://site.test/a/b/c/abcd1234/init.js']) {
    assert.ok(!sensor.test(url), url);
  }
});

test('anti-fraud proxies were generated for the bundled filter lists', () => {
  const {version} = JSON.parse(fs.readFileSync('assets/extensions/ubol/manifest.json', 'utf8'));
  assert.equal(antiFraud.ubol_version, version, 'uBOL changed: run node scripts/antifraud-proxies.cjs');
});
