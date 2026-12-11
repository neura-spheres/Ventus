use regex::{Regex, RegexSet};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[derive(Default)]
struct StrictBlockRules {
    domains: HashSet<String>,
    /// Regex rules restricted to specific request domains, indexed by domain for O(1) lookup.
    domain_regex_rules: HashMap<String, Vec<usize>>,
    /// Regex rules whose pattern requires a specific host label (e.g. `^[^:]+:\/\/([^:/]+\.)?foo\.`),
    /// indexed by lowercase label for O(host labels) lookup.
    host_label_regex_rules: HashMap<String, Vec<usize>>,
    /// Remaining global regex rules checked via a single SIMD-prefiltered RegexSet candidate filter.
    global_regex_set: Option<RegexSet>,
    global_regex_indices: Vec<usize>,
    regex_rules: Vec<StrictRegexRule>,
}

struct StrictRegexRule {
    domains: Vec<String>,
    excluded_domains: Vec<String>,
    regex: Regex,
}

#[derive(Deserialize)]
struct Manifest {
    declarative_net_request: Option<DeclarativeNetRequest>,
}

#[derive(Deserialize)]
struct DeclarativeNetRequest {
    rule_resources: Vec<RuleResource>,
}

#[derive(Deserialize)]
struct RuleResource {
    id: String,
    #[serde(default)]
    enabled: bool,
}

#[derive(Deserialize)]
struct DnrRule {
    condition: Option<DnrCondition>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DnrCondition {
    regex_filter: Option<String>,
    request_domains: Option<Vec<String>>,
    excluded_request_domains: Option<Vec<String>>,
    resource_types: Option<Vec<String>>,
    excluded_resource_types: Option<Vec<String>>,
}

pub fn matches(url: &str) -> bool {
    rules().matches(url)
}

fn rules() -> &'static StrictBlockRules {
    static RULES: OnceLock<StrictBlockRules> = OnceLock::new();
    RULES.get_or_init(load_rules)
}

fn load_rules() -> StrictBlockRules {
    let Some(dir) = ubol_dir() else {
        tracing::warn!("strictblock: ubol directory not found");
        return StrictBlockRules::default();
    };
    let enabled = enabled_rulesets(&dir);
    if enabled.is_empty() {
        tracing::warn!("strictblock: no enabled ubol rulesets found");
        return StrictBlockRules::default();
    }
    let mut rules = StrictBlockRules::default();
    let strict_dir = dir.join("rulesets").join("strictblock");
    for id in enabled {
        load_file(&strict_dir.join(format!("{id}.json")), &mut rules);
    }
    rules.finalize_indexes();
    rules
}

fn ubol_dir() -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(base) = exe.parent() {
            dirs.push(base.join("assets").join("extensions").join("ubol"));
            dirs.push(base.join("extensions").join("ubol"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("assets").join("extensions").join("ubol"));
    }
    dirs.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("extensions")
            .join("ubol"),
    );
    dirs.into_iter()
        .find(|dir| dir.join("manifest.json").exists())
}

fn enabled_rulesets(dir: &Path) -> HashSet<String> {
    let Ok(text) = fs::read_to_string(dir.join("manifest.json")) else {
        return HashSet::new();
    };
    let Ok(manifest) = serde_json::from_str::<Manifest>(&text) else {
        return HashSet::new();
    };
    manifest
        .declarative_net_request
        .map(|dnr| {
            dnr.rule_resources
                .into_iter()
                .filter(|resource| resource.enabled)
                .map(|resource| resource.id)
                .collect()
        })
        .unwrap_or_default()
}

fn load_file(path: &Path, rules: &mut StrictBlockRules) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(items) = serde_json::from_str::<Vec<DnrRule>>(&text) else {
        tracing::warn!("strictblock: failed to parse {}", path.display());
        return;
    };
    for item in items {
        let Some(condition) = item.condition else {
            continue;
        };
        if !applies_to_main_frame(&condition) {
            continue;
        }
        add_condition(condition, rules);
    }
}

fn add_condition(condition: DnrCondition, rules: &mut StrictBlockRules) {
    let domains = clean_domains(condition.request_domains.unwrap_or_default());
    let excluded_domains = clean_domains(condition.excluded_request_domains.unwrap_or_default());
    let regex = condition.regex_filter.unwrap_or_default();
    if domains.is_empty() && regex.trim().is_empty() {
        return;
    }
    if broad_regex(&regex) && !domains.is_empty() && excluded_domains.is_empty() {
        for domain in domains {
            if domain.contains('.') {
                rules.domains.insert(domain);
            }
        }
        return;
    }
    let Ok(regex) = Regex::new(&regex) else {
        return;
    };
    rules.regex_rules.push(StrictRegexRule {
        domains,
        excluded_domains,
        regex,
    });
}

fn applies_to_main_frame(condition: &DnrCondition) -> bool {
    if condition
        .excluded_resource_types
        .as_ref()
        .map(|types| has_resource_type(types, "main_frame"))
        .unwrap_or(false)
    {
        return false;
    }
    condition
        .resource_types
        .as_ref()
        .map(|types| has_resource_type(types, "main_frame"))
        .unwrap_or(true)
}

fn has_resource_type(types: &[String], needle: &str) -> bool {
    types.iter().any(|kind| kind == needle)
}

fn clean_domains(domains: Vec<String>) -> Vec<String> {
    domains
        .into_iter()
        .map(|domain| clean_domain(&domain))
        .filter(|domain| !domain.is_empty())
        .collect()
}

fn clean_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn broad_regex(regex: &str) -> bool {
    matches!(regex.trim(), "" | "^https?://.*")
}

impl StrictBlockRules {
    fn finalize_indexes(&mut self) {
        let mut global_patterns: Vec<String> = Vec::new();
        for (idx, rule) in self.regex_rules.iter().enumerate() {
            if !rule.domains.is_empty() {
                for domain in &rule.domains {
                    self.domain_regex_rules
                        .entry(domain.clone())
                        .or_default()
                        .push(idx);
                }
                continue;
            }
            if let Some(bucket) = extract_regex_host_bucket(rule.regex.as_str()) {
                match bucket {
                    HostBucket::Domain(domain) => {
                        self.domain_regex_rules.entry(domain).or_default().push(idx);
                    }
                    HostBucket::Label(label) => {
                        self.host_label_regex_rules
                            .entry(label)
                            .or_default()
                            .push(idx);
                    }
                }
                continue;
            }
            global_patterns.push(prefilter_pattern(rule.regex.as_str()));
            self.global_regex_indices.push(idx);
        }
        if !global_patterns.is_empty() {
            self.global_regex_set = regex::RegexSetBuilder::new(&global_patterns)
                .size_limit(32 * 1024 * 1024)
                .build()
                .ok();
        }
    }

    fn matches(&self, url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return false;
        }
        let Some(host) = parsed.host_str().map(clean_domain) else {
            return false;
        };
        if domain_set_matches(&host, &self.domains) {
            return true;
        }
        let url_str = parsed.as_str();
        // Check domain-scoped regex rules in O(host labels) instead of scanning all rules.
        if !self.domain_regex_rules.is_empty() {
            let mut suffix: &str = &host;
            loop {
                if let Some(indices) = self.domain_regex_rules.get(suffix) {
                    for &idx in indices {
                        let rule = &self.regex_rules[idx];
                        if !domain_matches(&host, &rule.excluded_domains, true)
                            && rule.regex.is_match(url_str)
                        {
                            return true;
                        }
                    }
                }
                match suffix.find('.') {
                    Some(dot) => suffix = &suffix[dot + 1..],
                    None => break,
                }
            }
        }
        // Check host-label-scoped regex rules in O(host labels).
        if !self.host_label_regex_rules.is_empty() {
            for label in host.split('.') {
                if let Some(indices) = self.host_label_regex_rules.get(label) {
                    for &idx in indices {
                        let rule = &self.regex_rules[idx];
                        if !domain_matches(&host, &rule.excluded_domains, true)
                            && rule.regex.is_match(url_str)
                        {
                            return true;
                        }
                    }
                }
            }
        }
        // Check remaining global regex rules in a single SIMD-prefiltered pass.
        if let Some(set) = &self.global_regex_set {
            if set.is_match(url_str) {
                for match_idx in set.matches(url_str).into_iter() {
                    let rule = &self.regex_rules[self.global_regex_indices[match_idx]];
                    if !domain_matches(&host, &rule.excluded_domains, true)
                        && rule.regex.is_match(url_str)
                    {
                        return true;
                    }
                }
            }
        } else if !self.global_regex_indices.is_empty() {
            for &idx in &self.global_regex_indices {
                if self.regex_rules[idx].matches(url_str, &host) {
                    return true;
                }
            }
        }
        false
    }
}

enum HostBucket {
    Domain(String),
    Label(String),
}

/// Extracts a guaranteed host domain or host label from standard uBOL host-anchored regexes
/// like `^[^:]+:\/\/([^:/]+\.)?example\.com\/.*` or `^[^:]+:\/\/([^:/]+\.)?example\..*`.
/// Returns `None` if the pattern has top-level alternation or ambiguous host matching.
fn extract_regex_host_bucket(pattern: &str) -> Option<HostBucket> {
    if has_top_level_alternation(pattern) {
        return None;
    }
    let rest = pattern
        .strip_prefix(r"^[^:]+:\/\/([^:/]+\.)?")
        .or_else(|| pattern.strip_prefix(r"^[^:]+://([^:/]+\.)?"))
        .or_else(|| pattern.strip_prefix(r"^https?:\/\/([^:/]+\.)?"))
        .or_else(|| pattern.strip_prefix(r"^https?://([^:/]+\.)?"))?;

    let mut host = String::new();
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'.' {
            host.push('.');
            i += 2;
        } else if b.is_ascii_alphanumeric() || b == b'-' {
            host.push((b as char).to_ascii_lowercase());
            i += 1;
        } else {
            break;
        }
    }
    if host.is_empty() {
        return None;
    }
    let tail = &rest[i..];
    // If followed immediately by `?`, `*`, `+`, `{`, the last literal character is optional.
    if tail.starts_with('?')
        || tail.starts_with('*')
        || tail.starts_with('+')
        || tail.starts_with('{')
    {
        return None;
    }
    // Complete domain followed by explicit path/query/port/end delimiter.
    let explicit_end = tail.is_empty()
        || tail.starts_with(r"\/")
        || tail.starts_with('/')
        || tail.starts_with(r"\?")
        || tail.starts_with(':')
        || tail.starts_with('$');
    if explicit_end && !host.ends_with('.') && host.contains('.') {
        let domain = clean_domain(&host);
        if domain.contains('.') {
            return Some(HostBucket::Domain(domain));
        }
    }
    // Host label followed by a literal dot (e.g. `topblockchainsolutions\..*` -> label `topblockchainsolutions`).
    // Exclude "www" since `matches()` strips leading `www.` via `clean_domain` before checking labels.
    if let Some(stem) = host.strip_suffix('.') {
        let label = stem.rsplit('.').next().unwrap_or("");
        if label.len() >= 3 && label != "www" {
            return Some(HostBucket::Label(label.to_string()));
        }
    }
    None
}

fn has_top_level_alternation(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut depth = 0usize;
    let mut in_class = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' if !in_class => {
                in_class = true;
                i += 1;
            }
            b']' if in_class => {
                in_class = false;
                i += 1;
            }
            b'(' if !in_class => {
                depth += 1;
                i += 1;
            }
            b')' if !in_class => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'|' if !in_class && depth == 0 => return true,
            _ => i += 1,
        }
    }
    false
}

/// Strips redundant leading `^.*` / `^.*?` and trailing `.*` from single-branch URL regexes
/// so `RegexSet` can engage its SIMD literal prefilter. Only used as a candidate prefilter
/// before verifying against the exact original `Regex`.
fn prefilter_pattern(pattern: &str) -> String {
    if has_top_level_alternation(pattern) {
        return pattern.to_string();
    }
    let mut s = pattern;
    if let Some(rest) = s.strip_prefix("^.*?") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix("^.*") {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix(".*") {
        if !rest.ends_with('\\') && !rest.is_empty() {
            s = rest;
        }
    }
    s.to_string()
}

fn domain_set_matches(host: &str, domains: &HashSet<String>) -> bool {
    if domains.is_empty() {
        return false;
    }
    if domains.contains(host) {
        return true;
    }
    let mut suffix = host;
    while let Some(dot) = suffix.find('.') {
        suffix = &suffix[dot + 1..];
        if !suffix.contains('.') {
            break;
        }
        if domains.contains(suffix) {
            return true;
        }
    }
    false
}

impl StrictRegexRule {
    fn matches(&self, url: &str, host: &str) -> bool {
        if !self.domains.is_empty() && !domain_matches(host, &self.domains, true) {
            return false;
        }
        if domain_matches(host, &self.excluded_domains, true) {
            return false;
        }
        self.regex.is_match(url)
    }
}

fn domain_matches(host: &str, domains: &[String], allow_tld: bool) -> bool {
    domains
        .iter()
        .any(|domain| domain_match(host, domain, allow_tld))
}

fn domain_match(host: &str, domain: &str, allow_tld: bool) -> bool {
    if host == domain {
        return true;
    }
    if !allow_tld && !domain.contains('.') {
        return false;
    }
    let Some(offset) = host.len().checked_sub(domain.len() + 1) else {
        return false;
    };
    host.ends_with(domain) && host.as_bytes().get(offset) == Some(&b'.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_rules_block_listed_domains_not_mail() {
        let rules = rules();
        let domain = rules
            .domains
            .iter()
            .find(|domain| matches!(url::Host::parse(domain), Ok(url::Host::Domain(_))))
            .unwrap();
        assert!(matches(&format!("https://{domain}/")));
        assert!(matches(&format!("https://www.{domain}/")));
        assert!(!matches("https://gmail.com/"));
        assert!(!matches("https://mail.google.com/mail/u/0/#inbox"));
    }

    #[test]
    fn domain_rules_match_subdomains_not_similar_names() {
        let rules = StrictBlockRules {
            domains: HashSet::from(["tracking.example".into()]),
            ..Default::default()
        };
        assert!(rules.matches("https://tracking.example/"));
        assert!(rules.matches("https://sub.tracking.example/"));
        assert!(!rules.matches("https://nottracking.example/"));
        assert!(!rules.matches("https://tracking.example.safe.example/"));
    }

    #[test]
    fn regex_rules_need_url_match() {
        let rule = StrictRegexRule {
            domains: vec!["com".to_string()],
            excluded_domains: Vec::new(),
            regex: Regex::new("^https://a\\.com/path$").unwrap(),
        };
        assert!(rule.matches("https://a.com/path", "a.com"));
        assert!(!rule.matches("https://gmail.com/", "gmail.com"));
    }
}
