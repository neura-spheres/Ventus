//! Device-only decisions. Never import these from account sync or apply them to other profiles.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use url::Url;

pub type Shared = std::sync::Arc<std::sync::Mutex<Policy>>;
pub const KEY: &str = "local_site_trust_v1";

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Policy {
    pub http: BTreeSet<String>,
    pub edge: BTreeSet<String>,
    pub legacy_enabled: bool,
    pub legacy: BTreeSet<String>,
    pub protocols: BTreeSet<String>,
    pub always_allow_protocols: BTreeSet<String>,
    pub certificates: BTreeSet<String>,
    pub downloads: BTreeSet<String>,
    pub auto_open: BTreeSet<String>,
    pub java: String,
    pub javaws: String,
    #[serde(skip)]
    pub https_only: bool,
    #[serde(skip)]
    grants: HashMap<String, (String, Instant)>,
    // WebView2 caches a host and certificate across ports. Java stays manual until
    // the asynchronous clear finishes, including when an old callback arrives late.
    #[serde(skip)]
    clearing_hosts: BTreeSet<String>,
    #[serde(skip)]
    pub clear_generation: u64,
    #[serde(skip)]
    db_path: Option<std::path::PathBuf>,
    #[serde(skip)]
    edit_seq: u64,
    #[serde(skip)]
    ui_stale: bool,
}

pub fn web_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub fn origin(value: &str) -> Option<String> {
    Some(web_url(value)?.origin().ascii_serialization())
}

/// Canonical `scheme://host[:port]` origin for any `http`/`https` URL, ignoring
/// embedded userinfo (`user:pass@`), path, query, and fragment. Unlike `origin()`,
/// this accepts URLs carrying userinfo so dialog labels and cross-origin checks
/// never fall back to raw URLs or silently fail open.
pub fn display_origin(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .then(|| url.origin().ascii_serialization())
}

/// Chromium's `IsOriginPotentiallyTrustworthy` subset for remembering external
/// protocol permissions: HTTPS or loopback (`localhost`, `127.0.0.1`, `[::1]`).
pub fn is_origin_trustworthy_for_protocol(value: &str) -> Option<String> {
    let url = web_url(value)?;
    let host = url.host_str()?;
    let trustworthy =
        url.scheme() == "https" || matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    trustworthy.then(|| url.origin().ascii_serialization())
}

/// Returns true when an external URI scheme is syntactically invalid or blocked
/// by Chromium's `kDeniedSchemes` / Windows Shell hardening blocklist.
pub fn protocol_scheme_denied(scheme: &str) -> bool {
    let s = scheme.trim().to_ascii_lowercase();
    if !(2..=40).contains(&s.len())
        || !s.as_bytes()[0].is_ascii_alphabetic()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    {
        return true;
    }
    matches!(
        s.as_str(),
        "http"
            | "https"
            | "ws"
            | "wss"
            | "ftp"
            | "sftp"
            | "data"
            | "javascript"
            | "jscript"
            | "vbscript"
            | "blob"
            | "neura"
            | "file"
            | "filesystem"
            | "about"
            | "shell"
            | "search"
            | "search-ms"
            | "ms-msdt"
            | "ms-cxh"
            | "ms-officecmd"
            | "ms-settings"
            | "ms-appinstaller"
            | "microsoft-edge"
            | "chrome"
            | "chrome-extension"
            | "edge"
            | "view-source"
            | "mhtml"
            | "res"
            | "hcp"
            | "disk"
            | "disks"
            | "afp"
            | "smb"
            | "rlogin"
            | "telnet"
    )
}

fn site(value: &str) -> Result<String, &'static str> {
    const ERROR: &str =
        "Enter an exact HTTP or HTTPS origin without a path, credentials or wildcards.";
    if value.len() > 2048
        || value.contains(['*', '\\', '@'])
        || value.chars().any(char::is_whitespace)
    {
        return Err(ERROR);
    }
    let (_, host) = value.split_once("://").ok_or(ERROR)?;
    if host.strip_suffix('/').unwrap_or(host).contains('/') {
        return Err(ERROR);
    }
    let url = Url::parse(value).map_err(|_| ERROR)?;
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(ERROR);
    }
    origin(value).ok_or(ERROR)
}

fn certificate_host(rule: &str) -> Option<String> {
    Url::parse(rule.split_once(' ')?.0)
        .ok()?
        .host_str()
        .map(str::to_owned)
}

fn canonical(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    url.set_fragment(None);
    Some(url.to_string())
}

impl Policy {
    pub fn load(conn: &rusqlite::Connection, https_only: bool) -> Shared {
        let mut policy = crate::storage::settings_store::get::<Self>(conn, KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        policy.https_only = https_only;
        policy.db_path = conn
            .path()
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from);
        std::sync::Arc::new(std::sync::Mutex::new(policy))
    }

    fn apply_stored(&mut self, stored: Option<Self>, https_only: bool) -> bool {
        let mut next = stored.unwrap_or_default();
        next.https_only = https_only;
        next.db_path.clone_from(&self.db_path);
        next.edit_seq = self.edit_seq;
        next.ui_stale = self.ui_stale;
        next.grants = self.grants.clone();
        next.clear_generation = self.clear_generation;
        next.clearing_hosts.clone_from(&self.clearing_hosts);
        for removed in &self.certificates {
            if !next.certificates.contains(removed) {
                next.record_removal(removed);
            }
        }
        if next == *self {
            return false;
        }
        *self = next;
        true
    }

    pub fn refresh(&mut self, conn: &rusqlite::Connection, https_only: bool) -> bool {
        let Ok(stored) = crate::storage::settings_store::get::<Self>(conn, KEY) else {
            return false;
        };
        let changed = self.apply_stored(stored, https_only);
        let stale = std::mem::take(&mut self.ui_stale);
        changed || stale
    }

    pub fn clear_ui_stale(&mut self) {
        self.ui_stale = false;
    }

    fn record_removal(&mut self, rule: &str) {
        if let Some(host) = certificate_host(rule) {
            self.clearing_hosts.insert(host);
            self.clear_generation += 1;
        }
    }

    pub fn certificates_cleared(&mut self, generation: u64) {
        if self.clear_generation == generation {
            self.clearing_hosts.clear();
        }
    }

    pub fn edit(&mut self, kind: &str, value: &str, remove: bool) -> Result<(), &'static str> {
        let value = value.trim();
        if kind == "legacy_enabled" {
            self.legacy_enabled = !remove;
            if remove {
                self.legacy.clear();
            }
            self.edit_seq = self.edit_seq.wrapping_add(1);
            return Ok(());
        }
        if kind == "legacy" && !remove && !self.legacy_enabled {
            return Err("Enable Legacy Mode first.");
        }
        if matches!(kind, "java" | "javaws") {
            let field = if kind == "java" {
                &mut self.java
            } else {
                &mut self.javaws
            };
            let value = if remove { "" } else { value };
            if !remove && !launcher_valid(value, kind) {
                return Err("Choose an existing local java.exe, javaw.exe or javaws.exe for this file type.");
            }
            if *field != value {
                let ext = if kind == "java" { "jar" } else { "jnlp" };
                self.auto_open
                    .retain(|rule| rule.split_whitespace().nth(1) != Some(ext));
                *field = value.to_owned();
                self.edit_seq = self.edit_seq.wrapping_add(1);
            }
            return Ok(());
        }
        let key = if remove {
            value.to_owned()
        } else {
            self.validated_rule(kind, value)?
        };
        let rules = match kind {
            "http" => &mut self.http,
            "edge" => &mut self.edge,
            "legacy" => &mut self.legacy,
            "protocols" => &mut self.protocols,
            "always_allow_protocols" => &mut self.always_allow_protocols,
            "certificates" => &mut self.certificates,
            "downloads" => &mut self.downloads,
            "auto_open" => &mut self.auto_open,
            _ => return Err("Unknown rule."),
        };
        if remove {
            if rules.remove(&key) && kind == "certificates" {
                self.record_removal(value);
            }
            if kind == "downloads" {
                self.auto_open
                    .retain(|r| !r.starts_with(&format!("{value} ")));
            }
            self.edit_seq = self.edit_seq.wrapping_add(1);
            return Ok(());
        }
        let inserted = rules.insert(key.clone());
        if kind == "downloads" && inserted {
            self.auto_open
                .retain(|r| !r.starts_with(&format!("{key} ")));
        }
        self.edit_seq = self.edit_seq.wrapping_add(1);
        Ok(())
    }

    pub fn validated_rule(&self, kind: &str, value: &str) -> Result<String, &'static str> {
        let value = value.trim();
        let key = if matches!(kind, "edge" | "http" | "legacy") {
            if kind == "legacy" && !self.legacy_enabled {
                return Err("Enable Legacy Mode first.");
            }
            let addr = site(value)?;
            if kind == "http" && !addr.starts_with("http://") {
                return Err("Use http:// for this exception.");
            }
            addr
        } else {
            let (addr, detail) = value.split_once(' ').ok_or("Enter a site and a rule.")?;
            let addr = site(addr)?;
            let detail = detail.trim().to_ascii_lowercase();
            match kind {
                "protocols" => {
                    if protocol_scheme_denied(&detail) {
                        return Err("Use a custom scheme name such as jnlp without ://.");
                    }
                }
                "always_allow_protocols" => {
                    if is_origin_trustworthy_for_protocol(&addr).is_none() {
                        return Err(
                            "Always-allow external apps require an HTTPS or localhost origin.",
                        );
                    }
                    if protocol_scheme_denied(&detail) {
                        return Err("This protocol scheme cannot be remembered.");
                    }
                }
                "certificates" => {
                    if !addr.starts_with("https://")
                        || detail.len() != 64
                        || !detail.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Err(
                            "Enter an HTTPS origin and the verified 64-digit SHA-256 fingerprint.",
                        );
                    }
                }
                "auto_open" => {
                    let (ext, digest) = detail
                        .split_once(' ')
                        .ok_or("Supply the expected SHA-256 hash.")?;
                    if !addr.starts_with("https://")
                        || !matches!(ext, "jar" | "jnlp")
                        || digest.len() != 64
                        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Err("Auto-open needs an HTTPS origin, Java file type and SHA-256 fingerprint.");
                    }
                    if !self.downloads.contains(&format!("{addr} {ext}")) {
                        return Err("Add a matching Keep Java downloads rule first.");
                    }
                    if ext == "jar" && !launcher_valid(&self.java, "java") {
                        return Err("Choose an installed JAR launcher first.");
                    }
                    if ext == "jnlp" && !launcher_valid(&self.javaws, "javaws") {
                        return Err("Choose an installed JNLP launcher first.");
                    }
                }
                "downloads" => {
                    if !addr.starts_with("https://") || !matches!(detail.as_str(), "jnlp" | "jar") {
                        return Err("Only HTTPS origins and Java files are supported.");
                    }
                }
                _ => return Err("Unknown rule."),
            }
            format!("{addr} {detail}")
        };
        let rules = match kind {
            "http" => &self.http,
            "edge" => &self.edge,
            "legacy" => &self.legacy,
            "protocols" => &self.protocols,
            "always_allow_protocols" => &self.always_allow_protocols,
            "certificates" => &self.certificates,
            "downloads" => &self.downloads,
            "auto_open" => &self.auto_open,
            _ => return Err("Unknown rule."),
        };
        if rules.len() >= 256 {
            return Err("Remove a rule before adding another.");
        }
        Ok(key)
    }

    pub fn allow_once(&mut self, tab: &str, address: &str) {
        self.grants
            .retain(|_, (_, when)| when.elapsed() < Duration::from_secs(30));
        if let Some(key) = canonical(address) {
            self.grants.insert(tab.to_owned(), (key, Instant::now()));
        }
    }

    pub fn intercept(&mut self, tab: &str, address: &str) -> bool {
        if address == "about:blank" {
            return false;
        }
        if let Some((key, when)) = self.grants.remove(tab) {
            if when.elapsed() < Duration::from_secs(30) && canonical(address).as_ref() == Some(&key)
            {
                return false;
            }
        }
        self.https_only && self.upgrade(address).is_some()
    }

    pub fn upgrade(&self, address: &str) -> Option<String> {
        let mut url = Url::parse(address).ok()?;
        if url.scheme() != "http"
            || matches!(
                url.host_str()?,
                "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]"
            )
            || self.http.contains(&url.origin().ascii_serialization())
        {
            return None;
        }
        url.set_scheme("https").ok()?;
        Some(url.to_string())
    }

    pub fn protocol_blocked(&self, initiator: &str, scheme: &str, user: bool) -> bool {
        if !self
            .protocols
            .iter()
            .any(|s| s.split_once(' ').is_some_and(|(_, v)| v == scheme))
        {
            return false;
        }
        !user
            || !origin(initiator).is_some_and(|o| self.protocols.contains(&format!("{o} {scheme}")))
    }

    pub fn is_protocol_always_allowed(&self, initiator: &str, scheme: &str) -> bool {
        let scheme = scheme.trim().to_ascii_lowercase();
        if protocol_scheme_denied(&scheme) {
            return false;
        }
        is_origin_trustworthy_for_protocol(initiator).is_some_and(|o| {
            self.always_allow_protocols
                .contains(&format!("{o} {scheme}"))
        })
    }

    pub fn java_command(
        &self,
        file: &std::path::Path,
    ) -> Option<std::io::Result<std::process::Command>> {
        let (_, kind) = java_kind(file)?;
        let program = if kind == "java" {
            &self.java
        } else {
            &self.javaws
        };
        if program.is_empty() {
            return None;
        }
        if !launcher_valid(program, kind) || !file.is_absolute() || !file.is_file() {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Java launcher or download is missing",
            )));
        }
        let mut command = std::process::Command::new(program);
        if kind == "java" {
            command.arg("-jar");
        }
        command.arg(file);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        Some(Ok(command))
    }

    // Only native WebView2 downloads with a known same-origin initiating page are eligible.
    pub fn java_rule(&self, source: &str, url: &str, path: &std::path::Path) -> Option<String> {
        let (ext, _) = java_kind(path)?;
        let parsed = web_url(source)?;
        let host = parsed.host_str()?;
        let site = parsed.origin().ascii_serialization();
        if parsed.scheme() != "https"
            || site != origin(url)?
            || self.clearing_hosts.contains(host)
            || self
                .certificates
                .iter()
                .any(|rule| certificate_host(rule).as_deref() == Some(host))
        {
            return None;
        }
        let key = format!("{site} {ext}");
        self.downloads.contains(&key).then_some(key)
    }

    fn auto_open_command(
        &self,
        source: &str,
        url: &str,
        path: &std::path::Path,
        key: &str,
        pin: &str,
    ) -> Option<std::io::Result<std::process::Command>> {
        if self.java_rule(source, url, path).as_deref() != Some(key)
            || !self.auto_open.contains(pin)
        {
            return None;
        }
        self.java_command(path)
    }
}

pub fn launcher_valid(path: &str, kind: &str) -> bool {
    let file = std::path::Path::new(path);
    if !file.is_absolute() || path.starts_with(['\\', '/']) || !file.is_file() {
        return false;
    }
    let name = file
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    matches!(
        (kind, name.as_str()),
        ("java", "java.exe" | "javaw.exe") | ("javaws", "javaws.exe")
    )
}

pub fn java_kind(path: &std::path::Path) -> Option<(&'static str, &'static str)> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jnlp" => Some(("jnlp", "javaws")),
        "jar" => Some(("jar", "java")),
        _ => None,
    }
}

fn java_pin(key: &str, path: &std::path::Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some(format!("{key} {:x}", hash.finalize()))
}

fn read_stored(path: &std::path::Path) -> Result<Option<Policy>, ()> {
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(path, flags).map_err(|_| ())?;
    let _ = conn.busy_timeout(Duration::from_millis(500));
    crate::storage::settings_store::get::<Policy>(&conn, KEY).map_err(|_| ())
}

/// Refreshes the in-memory policy from SQLite on disk when backed by a file database.
/// Returns `Ok(true)` when a certificate exception was removed since the last snapshot.
pub fn sync_from_disk(live: &Shared) -> Result<bool, ()> {
    for _ in 0..2 {
        let (path, seq) = {
            let guard = live.lock().unwrap();
            let Some(path) = guard.db_path.clone() else {
                return Ok(false);
            };
            (path, guard.edit_seq)
        };
        let stored = read_stored(&path)?;
        let mut guard = live.lock().unwrap();
        if guard.edit_seq != seq {
            continue;
        }
        let gen_before = guard.clear_generation;
        let https_only = guard.https_only;
        if guard.apply_stored(stored, https_only) {
            guard.ui_stale = true;
        }
        return Ok(guard.clear_generation != gen_before);
    }
    Err(())
}

/// Native downloads only. The initiating page and WebView2's final URL must agree.
/// A saved file is still available if a launcher is missing or the hash has changed.
pub fn settle_java(
    live: &Shared,
    source: &str,
    url: &str,
    part: &std::path::Path,
    target: &std::path::Path,
    overwrite: bool,
) -> std::io::Result<super::downloads::Settled> {
    use super::downloads::{finish_part, settle, Settled};
    if sync_from_disk(live).is_err() {
        return settle(part, target, overwrite);
    }
    let key = live.lock().unwrap().java_rule(source, url, target);
    let Some(key) = key.filter(|_| !target.exists()) else {
        return settle(part, target, overwrite);
    };
    let saved = finish_part(part, target, false)?;
    let prefix = format!("{key} ");
    let check_hash = live
        .lock()
        .unwrap()
        .auto_open
        .iter()
        .any(|r| r.starts_with(&prefix));
    // Hash outside the lock. Verify the authoritative policy again before dispatch.
    if check_hash {
        if let Some(pin) = java_pin(&key, &saved) {
            if sync_from_disk(live).is_ok() {
                let command = live
                    .lock()
                    .unwrap()
                    .auto_open_command(source, url, &saved, &key, &pin);
                if let Some(command) = command {
                    if let Err(err) = command.and_then(|mut cmd| cmd.spawn()) {
                        tracing::warn!(target:"ventus::dl",error=%err,"Java launch failed");
                    }
                }
            }
        }
    }
    Ok(Settled::Saved(saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    #[test]
    fn http_matches_normalized_origin_only() {
        let mut p = Policy::default();
        p.edit("http", "http://Office.TEST:80/", false).unwrap();
        assert_eq!(p.upgrade("http://office.test/login"), None);
        for url in [
            "http://office.test:81/",
            "http://a.office.test/",
            "http://office.test.evil.test/",
            "http://office.test@other.test/",
        ] {
            assert!(p.upgrade(url).is_some(), "{url}");
        }
        for addr in [
            "http://*.test",
            "http://a.test/p",
            "https://a.test",
            "http://u@a.test",
            "http://a.test?x",
            "http://a.test/a/..",
        ] {
            assert!(p.edit("http", addr, false).is_err())
        }
        for addr in ["http://localhost:91", "http://127.0.0.1", "http://[::1]"] {
            assert!(p.upgrade(addr).is_none())
        }
    }
    #[test]
    fn single_navigation_bound_to_tab_and_url() {
        let mut p = Policy {
            https_only: true,
            ..Default::default()
        };
        let addr = "http://a.test/?q=1";
        p.allow_once("a", addr);
        assert!(p.intercept("b", addr));
        assert!(!p.intercept("a", addr));
        assert!(p.intercept("a", addr));
        p.allow_once("a", addr);
        assert!(p.intercept("a", "http://a.test/?q=2"));
        assert!(p.intercept("a", addr));
        p.allow_once("a", addr);
        assert!(!serde_json::to_string(&p).unwrap().contains("a.test"));
    }
    #[test]
    fn rules_do_not_grant_other_permissions() {
        let mut p = Policy::default();
        p.edit("protocols", "https://portal.test jnlp", false)
            .unwrap();
        assert!(!p.protocol_blocked("https://portal.test", "jnlp", true));
        assert!(p.protocol_blocked("https://portal.test", "jnlp", false));
        assert!(p.protocol_blocked("https://other.test", "jnlp", true));
        assert!(!p.protocol_blocked("https://other.test", "mailto", true));
        p.edit("protocols", "https://portal.test jnlp", true)
            .unwrap();
        assert!(!p.protocol_blocked("https://other.test", "jnlp", false));
        for (kind, value) in [
            ("downloads", "http://a.test jar"),
            ("downloads", "https://a.test exe"),
            ("certificates", "https://a.test abc"),
            ("protocols", "https://a.test file"),
        ] {
            assert!(p.edit(kind, value, false).is_err());
        }
    }

    #[test]
    fn ordinary_downloads_stay_in_review_and_only_matched_files_are_kept() {
        use super::super::downloads::Settled;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let live = Shared::default();
        let part = dir.join("part");
        let target = dir.join("app.jar");
        let site = "https://office.test";
        let request = || settle_java(&live, site, site, &part, &target, false).unwrap();
        std::fs::write(&part, b"new").unwrap();
        assert!(matches!(request(), Settled::Review));
        live.lock()
            .unwrap()
            .edit("downloads", "https://office.test jar", false)
            .unwrap();
        assert!(matches!(request(), Settled::Saved(_)));
        std::fs::write(&part, b"changed").unwrap();
        assert!(matches!(request(), Settled::Review));
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn revoked_hosts_wait_for_the_latest_cache_clear_across_ports() {
        let mut p = Policy::default();
        let site = "https://app.test:8443";
        p.edit("downloads", &format!("{site} jar"), false).unwrap();
        let eligible = |p: &Policy| p.java_rule(site, site, Path::new("app.jar")).is_some();
        for digit in ["a", "b"] {
            let pin = format!("https://app.test {}", digit.repeat(64));
            p.edit("certificates", &pin, false).unwrap();
            assert!(!eligible(&p));
            p.edit("certificates", &pin, true).unwrap();
            assert!(!eligible(&p));
        }
        p.certificates_cleared(1);
        assert!(!eligible(&p));
        p.certificates_cleared(2);
        assert!(eligible(&p));
    }

    #[test]
    fn exact_java_type_and_origin_only() {
        let mut p = Policy::default();
        p.edit("downloads", "https://app.test jnlp", false).unwrap();
        let test = |site: &str, file: &str| {
            p.java_rule("https://app.test/start", site, Path::new(file))
                .is_some()
        };
        assert!(test("https://app.test/file", "launch.JNLP"));
        assert!(!test("https://app.test:8443/file", "launch.jnlp"));
        assert!(!test("https://cdn.test/file", "launch.jnlp"));
        assert!(!test("https://app.test/file", "launch.jar"));
        assert!(!test("https://app.test/file", "launch.jnlp.exe"));
        assert!(p
            .edit("auto_open", "https://app.test jnlp abc", false)
            .is_err());
        p.edit(
            "certificates",
            &format!("https://app.test {}", "a".repeat(64)),
            false,
        )
        .unwrap();
        assert!(p
            .java_rule("https://app.test", "https://app.test", Path::new("x.jnlp"))
            .is_none());
    }

    #[cfg(windows)]
    #[test]
    fn pin_checks_file_bytes_and_launcher_uses_separate_arguments() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let mut p = Policy::default();
        for (ext, kind, exe) in [
            ("jar", "java", "java.exe"),
            ("jnlp", "javaws", "javaws.exe"),
        ] {
            let launcher = dir.join(exe);
            std::fs::write(&launcher, b"").unwrap();
            let file = dir.join(format!("test (1) & app.{ext}"));
            std::fs::write(&file, b"abc").unwrap();
            assert!(p.java_command(&file).is_none());
            let key = format!("https://app.test {ext}");
            let pin = java_pin(&key, &file).unwrap();
            assert!(p.edit("auto_open", &pin, false).is_err());
            p.edit("downloads", &key, false).unwrap();
            assert!(p.edit("auto_open", &pin, false).is_err());
            p.edit("downloads", &key, true).unwrap();
            {
                p.edit(kind, launcher.to_str().unwrap(), false).unwrap();
                let cmd = p.java_command(&file).unwrap().unwrap();
                let args = cmd.get_args().collect::<Vec<_>>();
                assert_eq!(args.len(), if ext == "jar" { 2 } else { 1 });
                assert_eq!(*args.last().unwrap(), file.as_os_str());
                if ext == "jar" {
                    assert_eq!(args[0], "-jar");
                }
            }
            assert!(p.edit("auto_open", &pin, false).is_err());
            p.edit("downloads", &key, false).unwrap();
            p.edit("auto_open", &pin, false).unwrap();
            assert!(p.auto_open.contains(&pin));
            let other = "https://other.test jar";
            p.edit("downloads", other, false).unwrap();
            p.edit("auto_open", &format!("{other} {}", "1".repeat(64)), false)
                .unwrap();
            assert!(p
                .auto_open_command(
                    "https://app.test",
                    "https://app.test/file",
                    &file,
                    &key,
                    &pin
                )
                .unwrap()
                .is_ok());
            p.edit("downloads", other, true).unwrap();
            std::fs::write(&file, b"changed").unwrap();
            assert!(!p.auto_open.contains(&java_pin(&key, &file).unwrap()));
        }
        p.edit("java", "", true).unwrap();
        assert!(p.java.is_empty());
        assert!(!p.javaws.is_empty());
        assert_eq!(p.auto_open.len(), 1);
        assert!(p.auto_open.first().unwrap().contains(" jnlp "));
        p.edit("downloads", "https://app.test jnlp", true).unwrap();
        assert!(p.auto_open.is_empty());
        p.edit("javaws", "", true).unwrap();
        assert!(p.javaws.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn validated_rule_enforces_rule_capacity_limit() {
        let mut p = Policy::default();
        for idx in 0..256 {
            p.edit("http", &format!("http://host-{idx}.test"), false)
                .unwrap();
        }
        assert!(p.validated_rule("http", "http://host-256.test").is_err());
    }

    #[test]
    fn sync_from_disk_observes_cross_window_cert_revocation_and_blocks_stale_java_settle() {
        use super::super::downloads::Settled;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("neura.db");
        let writer = crate::storage::database::open(&db).unwrap();
        crate::storage::migrations::run(&writer).unwrap();
        let reader = crate::storage::database::open(&db).unwrap();

        let site = "https://internal.test";
        let pin = format!("{site} {}", "a".repeat(64));
        let mut initial = Policy::default();
        initial.edit("certificates", &pin, false).unwrap();
        initial
            .edit("downloads", &format!("{site} jar"), false)
            .unwrap();
        crate::storage::settings_store::set(&writer, KEY, &initial).unwrap();

        // Simulate an unfocused second window loaded with the initial policy.
        let unfocused = Policy::load(&reader, true);
        assert!(unfocused.lock().unwrap().certificates.contains(&pin));

        // Window A revokes the certificate exception in SQLite.
        let mut revoked = initial.clone();
        revoked.edit("certificates", &pin, true).unwrap();
        crate::storage::settings_store::set(&writer, KEY, &revoked).unwrap();

        // Unfocused Window B verifies against SQLite before trusting the certificate.
        assert_eq!(sync_from_disk(&unfocused), Ok(true));
        {
            let guard = unfocused.lock().unwrap();
            assert!(!guard.certificates.contains(&pin));
            assert!(guard.clear_generation > 0);
            // Revoked host keeps Java downloads in manual review until cleared.
            assert!(guard.java_rule(site, site, Path::new("app.jar")).is_none());
        }
        // Focus refresh still reports a change so Window B's chrome UI updates.
        assert!(unfocused.lock().unwrap().refresh(&reader, true));

        // After the clear completes, revoke the Keep rule in Window A while Window B is unfocused.
        let gen = unfocused.lock().unwrap().clear_generation;
        unfocused.lock().unwrap().certificates_cleared(gen);
        assert!(unfocused
            .lock()
            .unwrap()
            .java_rule(site, site, Path::new("app.jar"))
            .is_some());
        let mut no_download = revoked.clone();
        no_download
            .edit("downloads", &format!("{site} jar"), true)
            .unwrap();
        crate::storage::settings_store::set(&writer, KEY, &no_download).unwrap();

        let part = dir.join("download.part");
        let target = dir.join("app.jar");
        std::fs::write(&part, b"jar-bytes").unwrap();
        let settled = settle_java(&unfocused, site, site, &part, &target, false).unwrap();
        assert!(matches!(settled, Settled::Review));
        assert!(!target.exists());

        drop(reader);
        drop(writer);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn always_allow_protocols_are_isolated_from_strict_protocol_blocks() {
        let mut p = Policy::default();
        p.edit(
            "always_allow_protocols",
            "https://antigravity.google antigravity",
            false,
        )
        .unwrap();
        assert!(p.is_protocol_always_allowed("https://antigravity.google/auth", "antigravity"));
        assert!(!p.is_protocol_always_allowed("https://other.test/auth", "antigravity"));
        // Must NOT cause other origins to be blocked by strict `trust.protocols`.
        assert!(!p.protocol_blocked("https://other.test", "antigravity", true));

        // Localhost HTTP is trustworthy; remote plain HTTP is not.
        p.edit(
            "always_allow_protocols",
            "http://localhost:3000 vscode",
            false,
        )
        .unwrap();
        assert!(p.is_protocol_always_allowed("http://localhost:3000/open", "vscode"));
        assert!(p
            .edit("always_allow_protocols", "http://example.com vscode", false)
            .is_err());

        // Dangerous schemes are always denied.
        for bad in ["file", "shell", "search-ms", "ms-msdt", "vbscript", "mhtml"] {
            assert!(protocol_scheme_denied(bad), "{bad} must be denied");
            assert!(p
                .edit(
                    "always_allow_protocols",
                    &format!("https://a.test {bad}"),
                    false
                )
                .is_err());
        }
    }

    #[test]
    fn display_origin_strips_userinfo_while_trust_origin_rejects_it() {
        let with_userinfo = "https://user:pass@evil.example:8443/login?a=1";
        assert_eq!(origin(with_userinfo), None);
        assert_eq!(
            display_origin(with_userinfo).as_deref(),
            Some("https://evil.example:8443")
        );
        assert_eq!(display_origin("about:blank"), None);
        assert_eq!(display_origin("javascript:alert(1)"), None);
    }
}
