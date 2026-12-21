// Finds sites' own copies of anti-fraud services that the bundled filter lists block, and
// writes them into src/ui/antifraud.json. A site often serves its fraud check from its own
// host (claude.ai loads Sift from s-cdn.anthropic.com), so a vendor list alone misses it.
// The host's DNS gives it away: it is a CNAME into the vendor's network. This is the CNAME
// uncloaking ad blockers use to find disguised trackers, turned around.
// Run after updating assets/extensions/ubol:  node scripts/antifraud-proxies.cjs
const fs = require('node:fs');
const dns = require('node:dns').promises;

const UBOL = 'assets/extensions/ubol';
const DATA = 'src/ui/antifraud.json';

// Block rules that name one concrete host, e.g. "||s-cdn.anthropic.com/s.js".
function blockedHosts() {
  const details = JSON.parse(fs.readFileSync(`${UBOL}/rulesets/ruleset-details.json`, 'utf8'));
  const rules = new Map();
  for (const {id} of details.filter(set => set.enabled)) {
    for (const rule of JSON.parse(fs.readFileSync(`${UBOL}/rulesets/main/${id}.json`, 'utf8'))) {
      const filter = rule.action.type === 'block' && rule.condition.urlFilter;
      const host = filter && /^\|\|([a-z0-9-]+(?:\.[a-z0-9-]+)+)[/^]/i.exec(filter);
      if (!host) continue;
      const name = host[1].toLowerCase();
      if (!rules.has(name)) rules.set(name, new Set());
      rules.get(name).add(filter);
    }
  }
  return rules;
}

async function cnameChain(host) {
  const chain = [];
  for (let name = host; chain.length < 8;) {
    try {
      [name] = await dns.resolveCname(name);
    } catch {
      break;
    }
    chain.push(name.toLowerCase());
  }
  return chain;
}

const underDomain = (host, domain) => host === domain || host.endsWith(`.${domain}`);

async function main() {
  const data = JSON.parse(fs.readFileSync(DATA, 'utf8'));
  const vendors = Object.entries(data.vendors);
  const vendorOf = host => vendors.find(([, domains]) => domains.some(domain => underDomain(host, domain)));
  const rules = blockedHosts();
  // The vendors' own hosts are already allowed by the vendor rule.
  const hosts = [...rules.keys()].filter(host => !vendorOf(host));
  const proxies = [];
  let next = 0;
  await Promise.all(Array.from({length: 32}, async () => {
    while (next < hosts.length) {
      const host = hosts[next++];
      const target = (await cnameChain(host)).find(vendorOf);
      if (target) {
        for (const urlFilter of rules.get(host)) proxies.push({urlFilter, vendor: vendorOf(target)[0], cname: target});
      }
    }
  }));
  proxies.sort((a, b) => a.urlFilter.localeCompare(b.urlFilter));
  data.ubol_version = JSON.parse(fs.readFileSync(`${UBOL}/manifest.json`, 'utf8')).version;
  data.proxies = proxies;
  fs.writeFileSync(DATA, `${JSON.stringify(data, null, 2)}\n`);
  console.log(`checked ${hosts.length} hosts, found ${proxies.length} anti-fraud proxies`);
  for (const proxy of proxies) console.log(`  ${proxy.urlFilter} -> ${proxy.cname} (${proxy.vendor})`);
}

main();
