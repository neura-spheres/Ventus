pub struct AdBlockEngine {
    pub exceptions: Vec<String>,
    pub enabled: bool,
}

pub const BUILTIN_AD_BLOCK_EXCEPTION_HOSTS: &[&str] =
    &["ecosia.org", "sp.ecosia.org", "syndicatedsearch.goog"];

impl AdBlockEngine {
    pub fn new(enabled: bool, exceptions: &[String]) -> Self {
        Self {
            exceptions: exceptions.iter().map(|s| normalize_host(s)).collect(),
            enabled,
        }
    }

    pub fn init_script(&self) -> &str {
        ""
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn toggle_exception(&mut self, host: &str) -> bool {
        let host = normalize_host(host);
        if is_builtin_exception_host(&host) {
            return true;
        }
        if let Some(pos) = self.exceptions.iter().position(|e| e == &host) {
            self.exceptions.remove(pos);
            return false;
        }
        self.exceptions.push(host);
        true
    }

    pub fn set_exceptions(&mut self, exceptions: Vec<String>) {
        self.exceptions = exceptions.iter().map(|s| normalize_host(s)).collect();
    }

    pub fn exceptions(&self) -> &[String] {
        &self.exceptions
    }

    pub fn is_site_excepted(&self, url: &str) -> bool {
        is_site_excepted(url, &self.exceptions)
    }
}

pub fn is_site_excepted(url: &str, exceptions: &[String]) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = u.host_str() else {
        return false;
    };
    host_matches_list(host, exceptions) || is_builtin_exception_host(host)
}

pub fn is_builtin_exception(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = u.host_str() else {
        return false;
    };
    is_builtin_exception_host(host)
}

pub fn is_builtin_exception_host(host: &str) -> bool {
    host_matches_list(host, BUILTIN_AD_BLOCK_EXCEPTION_HOSTS)
}

pub fn normalize_host(host: &str) -> String {
    if let Ok(url) = url::Url::parse(host) {
        if let Some(host) = url.host_str() {
            return host.to_lowercase().trim_start_matches("www.").to_string();
        }
    }
    host.to_lowercase()
        .trim_start_matches("www.")
        .split('/')
        .next()
        .unwrap_or_default()
        .to_string()
}

pub fn host_matches_list<S: AsRef<str>>(host: &str, list: &[S]) -> bool {
    let host = normalize_host(host);
    let parts: Vec<&str> = host.split('.').collect();
    for i in 0..parts.len().saturating_sub(1).max(1) {
        let candidate = parts[i..].join(".");
        if list.iter().any(|item| item.as_ref() == candidate) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_label_hosts_can_be_excepted() {
        assert!(host_matches_list("localhost", &["localhost"]));
        assert!(!host_matches_list("example.com", &["com"]));
    }

    #[test]
    fn ecosia_hosts_are_builtin_exceptions() {
        assert!(is_site_excepted(
            "https://www.ecosia.org/search?q=trees",
            &[]
        ));
        assert!(is_site_excepted("http://sp.ecosia.org/search?q=trees", &[]));
        assert!(is_site_excepted("https://syndicatedsearch.goog/ads", &[]));
        assert!(!is_site_excepted(
            "https://example.com/search?q=ecosia",
            &[]
        ));
        assert!(!is_site_excepted(
            "https://fake-syndicatedsearch.goog.example",
            &[]
        ));
    }

    #[test]
    fn builtin_exceptions_are_not_added_to_user_exceptions() {
        let mut engine = AdBlockEngine::new(true, &[]);
        assert!(engine.toggle_exception("https://www.ecosia.org/"));
        assert!(engine.exceptions().is_empty());
    }
}
