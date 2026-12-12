use regex::{Regex, RegexSet};
use regex_syntax::{
    hir::{Hir, HirKind},
    Parser,
};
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
    /// Required literals for unscoped rules. Every candidate still runs the original regex.
    global_literal_set: Option<RegexSet>,
    global_literal_indices: Vec<usize>,
    global_fallback_indices: Vec<usize>,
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
        let mut global_literals = Vec::new();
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
            let literal = Parser::new()
                .parse(rule.regex.as_str())
                .ok()
                .as_ref()
                .and_then(required_literal)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .map(regex::escape);
            if let Some(literal) = literal {
                global_literals.push(literal);
                self.global_literal_indices.push(idx);
            } else {
                self.global_fallback_indices.push(idx);
            }
        }
        if !global_literals.is_empty() {
            self.global_literal_set = regex::RegexSetBuilder::new(&global_literals)
                .size_limit(32 * 1024 * 1024)
                .build()
                .ok();
            if self.global_literal_set.is_none() {
                self.global_fallback_indices
                    .append(&mut self.global_literal_indices);
            }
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
        if let Some(set) = &self.global_literal_set {
            if set.is_match(url_str)
                && set.matches(url_str).into_iter().any(|match_idx| {
                    self.regex_rules[self.global_literal_indices[match_idx]].matches(url_str, &host)
                })
            {
                return true;
            }
        }
        self.global_fallback_indices
            .iter()
            .any(|&idx| self.regex_rules[idx].matches(url_str, &host))
    }
}

/// A literal from a required part of the parsed expression appears in every match.
/// Alternation and optional repeats offer no single guaranteed literal here.
fn required_literal(hir: &Hir) -> Option<&[u8]> {
    match hir.kind() {
        HirKind::Literal(literal) if literal.0.len() >= 3 => Some(&literal.0),
        HirKind::Capture(capture) => required_literal(&capture.sub),
        HirKind::Concat(parts) => parts
            .iter()
            .filter_map(required_literal)
            .max_by_key(|s| s.len()),
        HirKind::Repetition(repeat) if repeat.min > 0 => required_literal(&repeat.sub),
        _ => None,
    }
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
    fn unscoped_regexes_keep_their_original_url_semantics() {
        let mut rules = StrictBlockRules::default();
        add_condition(
            DnrCondition {
                regex_filter: Some(r"^https?://([^:/]+\.)?catalog\.test".to_string()),
                excluded_request_domains: Some(vec!["catalog.testing".to_string()]),
                ..Default::default()
            },
            &mut rules,
        );
        rules.finalize_indexes();
        assert!(rules.matches("https://catalog.test/"));
        assert!(rules.matches("https://sub.catalog.test/"));
        assert!(rules.matches("https://catalog.testimonials/"));
        assert!(!rules.matches("https://catalog.testing/"));
        assert!(!rules.matches("https://unrelated.test/"));
    }

    #[test]
    fn indexed_matcher_agrees_with_linear_matching_for_bundled_rules() {
        let rules = rules();
        let mut domains: Vec<_> = rules.domains.iter().collect();
        domains.sort_unstable();
        let mut corpus = vec![
            "https://mail.google.com/mail/u/0/#inbox".into(),
            "https://example.test/".into(),
            "http://localhost:8080/page".into(),
            "https://example.test/offers?source=home".into(),
            "https://[::1]/".into(),
        ];
        for domain in domains.iter().step_by(383) {
            corpus.push(format!("https://{domain}/"));
            corpus.push(format!("http://www.{domain}/sample?q=search"));
            corpus.push(format!("https://{domain}.example.test/"));
        }
        // Include literal host prefixes from the bundle even if the rule also needs a path.
        let prefix = Regex::new(r"\)\?([a-z0-9-]+(?:\\\.[a-z0-9-]+)+)").unwrap();
        for rule in &rules.regex_rules {
            if let Some(host) = prefix.captures(rule.regex.as_str()).and_then(|c| c.get(1)) {
                let host = host.as_str().replace(r"\.", ".");
                corpus.push(format!("https://{host}/"));
                corpus.push(format!("https://www.{host}/home"));
            }
        }

        for url in corpus {
            let Ok(parsed) = url::Url::parse(&url) else {
                continue;
            };
            let host = clean_domain(parsed.host_str().unwrap());
            let linear = rules
                .domains
                .iter()
                .any(|domain| domain_match(&host, domain, false))
                || rules
                    .regex_rules
                    .iter()
                    .any(|rule| rule.matches(parsed.as_str(), &host));
            assert_eq!(rules.matches(&url), linear, "{url}");
        }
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
