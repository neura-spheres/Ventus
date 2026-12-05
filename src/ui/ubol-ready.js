(() => {
  // Ventus allow rules. EasyPrivacy blocks whole Statsig hosts, which also cuts sites off
  // from their feature flags (claude.ai could fall back to an old layout). Fetching flags
  // is not tracking, so only those endpoints are allowed; Statsig event logging on the
  // same hosts (/v1/rgstr, /v1/log_event) stays blocked. IDs live in 7,000,000+, a band
  // uBOL never touches (its own rules are < 5,000,000, trusted sites 8,000,000, user
  // rules >= 9,000,000), so its updates can't wipe them. Priority 100 beats list blocks
  // (10) and strict block (29) but not the user's own rules or trusted sites.
  // Plain URL filters, not a regex: Chrome rejects regexes over 2 KB once compiled.
  // requestDomains also covers subdomains (api.statsig.com); "^" ends the path, so
  // "/v1/initialize^" matches "/v1/initialize" and "/v1/initialize?..." only.
  const STATSIG_HOSTS = ['statsig.anthropic.com', 'statsig.com', 'statsigapi.net',
    'featuregates.org', 'featureassets.org', 'prodregistryv2.org'];
  const FLAG_PATHS = ['initialize', 'download_config_specs', 'get_config', 'get_layer', 'check_gate'];
  // Bot and fraud checks EasyPrivacy also blocks: without them sign-in pages answer
  // "Couldn't verify your browser" or loop on captchas.
  const VERIFY_RULES = [
    {urlFilter: '||s-cdn.anthropic.com/s.js', resourceTypes: ['script']},
    {requestDomains: ['a.hcaptcha.com']},
    // EasyPrivacy's "/referrer.js" also matches X's sign-in referrer.json; its own exception
    // only covers the old api.twitter.com host.
    {urlFilter: '||api.x.com/1.1/onboarding/referrer.json', domainType: 'firstParty'},
  ];
  const VENTUS_RULES = FLAG_PATHS.map(path => ({
    urlFilter: `/v1/${path}^`,
    requestDomains: STATSIG_HOSTS,
    resourceTypes: ['xmlhttprequest', 'other'],
  })).concat(VERIFY_RULES).map((condition, i) => ({
    id: 7000001 + i,
    priority: 100,
    action: {type: 'allow'},
    condition,
  }));
  const applyVentusRules = async () => {
    try {
      await chrome.declarativeNetRequest.updateDynamicRules({
        removeRuleIds: VENTUS_RULES.map(rule => rule.id),
        addRules: VENTUS_RULES,
      });
      const ids = VENTUS_RULES.map(rule => rule.id);
      const active = await chrome.declarativeNetRequest.getDynamicRules({ruleIds: ids});
      return active.length;
    } catch (error) {
      // Never let these extras keep the blocker itself from starting.
      return `error: ${error && error.message || error}`;
    }
  };
  const waitForReady = async () => {
    try {
      // uBOL answers this only after its startup tasks and script registration finish.
      const config = await chrome.runtime.sendMessage({what: 'getOptionsPageData'});
      if (!config) throw new Error('Background not ready');
      const ventusRules = await applyVentusRules();
      // Leave excepted sites alone; filtering stays on everywhere else.
      const want = __UBOL_SITES__;
      const {none} = await chrome.runtime.sendMessage({what: 'getFilteringModeDetails'});
      for (const hostname of none.filter(host => host !== 'all-urls' && !want.includes(host))) {
        await chrome.runtime.sendMessage({what: 'setFilteringMode', hostname, level: config.defaultFilteringMode});
      }
      for (const hostname of want) {
        await chrome.runtime.sendMessage({what: 'setFilteringMode', hostname, level: 0});
      }
      const scripts = await chrome.scripting.getRegisteredContentScripts();
      const rulesets = await chrome.declarativeNetRequest.getEnabledRulesets();
      const ready = config.hasOmnipotence && config.defaultFilteringMode >= 2 &&
        rulesets.includes('ublock-filters') &&
        scripts.some(script => script.id === 'scriptlets-main' && script.runAt === 'document_start');
      window.ipc.postMessage(JSON.stringify({ready: !!ready, mode: config.defaultFilteringMode, ventusRules,
        broadPermissions: config.hasOmnipotence, rulesets: rulesets.length,
        scripts: scripts.map(script => ({id: script.id, runAt: script.runAt}))}));
    } catch {
      setTimeout(waitForReady, 100);
    }
  };
  window.addEventListener('DOMContentLoaded', waitForReady, {once: true});
})();
