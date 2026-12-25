use url::Url;

/// Well-known tracking query parameters that carry no page content.
/// Stripped from URLs before display and before saving to history.
static TRACKING_PARAMS: &[&str] = &[
    // UTM standard
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_content",
    "utm_term",
    "utm_id",
    // Google Ads
    "gclid",
    "gclsrc",
    "gad_source",
    "gad_campaignid",
    "gbraid",
    "wbraid",
    // Generic Google campaign fields (chatgpt.com ads style)
    "c_id",
    "c_agid",
    "c_crid",
    "c_kwid",
    "c_ims",
    "c_pms",
    "c_nw",
    "c_dvc",
    // Meta / Facebook
    "fbclid",
    "igshid",
    // Microsoft / Bing
    "msclkid",
    // Mailchimp
    "mc_cid",
    "mc_eid",
    // Twitter / X
    "twclid",
    // LinkedIn
    "li_fat_id",
    // Pinterest
    "epik",
    // Yandex
    "yclid",
    // TikTok
    "ttclid",
    // Google Analytics client ID appended by some sites
    "_ga",
    "_gid",
    "_gl",
];

/// Strip tracking query parameters and resolve Google redirect URLs.
/// Returns the cleaned URL; returns the original string unchanged on parse failure.
pub fn clean_tracking_url(raw: &str) -> String {
    // Fast path: URLs without a query string cannot have tracking params or Google /url?q=.
    if !raw.contains('?') {
        return raw.to_string();
    }
    let Ok(mut parsed) = Url::parse(raw) else {
        return raw.to_string();
    };

    // Resolve Google redirect: google.com/url?q=TARGET
    if let Some(host) = parsed.host_str() {
        // Dot boundary: evilgoogle.com must not get its page shown under the target's URL.
        let host = host.to_ascii_lowercase();
        if parsed.path() == "/url" && (host == "google.com" || host.ends_with(".google.com")) {
            // Only a web target: the address bar must never show `q=javascript:…` or `q=file://…`.
            if let Some(target) = parsed
                .query_pairs()
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.into_owned())
                .filter(|target| is_valid_url(target))
            {
                return clean_tracking_url(&target);
            }
        }
    }

    // Fast path: check without allocating if any query param is a tracking param.
    let has_tracking = parsed
        .query_pairs()
        .any(|(k, _)| TRACKING_PARAMS.contains(&k.as_ref()));
    if !has_tracking {
        return raw.to_string();
    }

    // Strip known tracking params
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !TRACKING_PARAMS.contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear();
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in kept {
            pairs.append_pair(&k, &v);
        }
    }
    parsed.to_string()
}

pub fn is_valid_url(s: &str) -> bool {
    Url::parse(s)
        .map(|u| u.scheme() == "http" || u.scheme() == "https")
        .unwrap_or(false)
}

/// A link a content page asks to open in a new tab: an http(s) URL or a bare host such as
/// `example.com/path`, the only forms its drop handler sends. A page can forge that IPC, and
/// Chromium never lets a page open file:// or browser-internal URLs.
pub fn is_droppable_link(raw: &str) -> bool {
    let raw = raw.trim();
    if is_valid_url(raw) {
        return true;
    }
    let host = raw.split(['/', '?', '#']).next().unwrap_or_default();
    let tld = host.rsplit('.').next().unwrap_or_default();
    host.contains('.')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// The web address to keep for a bookmark. A bare `example.com`, as dragged text often is, gets
/// `https://`: without it the bookmark opens nowhere else and never syncs.
pub fn web_address(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if is_valid_url(raw) {
        return Some(raw.to_string());
    }
    is_droppable_link(raw).then(|| format!("https://{raw}"))
}

pub fn extract_domain(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| url.to_string())
}

pub fn extract_favicon_url(page_url: &str) -> Option<String> {
    let u = Url::parse(page_url).ok()?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    let host = u.host_str()?;
    Some(format!("{}://{}/favicon.ico", u.scheme(), host))
}

pub fn sanitize_url_for_display(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.")
        .to_string()
}

pub fn is_chatgpt_sign_in_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| is_chatgpt_sign_in(&url))
}
fn is_chatgpt_sign_in(url: &Url) -> bool {
    (url.scheme() == "https"
        && url.host_str() == Some("auth.openai.com")
        && url.path() == "/api/accounts/authorize"
        && url.query_pairs().any(|(key, _)| key == "ext_agent_host_id"))
        || (url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.path() == "/auth/callback"
            && url.query_pairs().any(|(key, _)| key == "state"))
}

/// Scheme, host and port match. An unparsable side never matches.
pub fn same_origin(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    // Local files have opaque origins: a file page may only stand for another file on its host.
    if a.scheme() == "file" || b.scheme() == "file" {
        return a.scheme() == b.scheme() && a.host_str() == b.host_str();
    }
    // origin() reads blob:https://site/… as https://site, and opaque origins (data:) never match.
    let (a, b) = (a.origin(), b.origin());
    a.is_tuple() && a == b
}

pub fn log_url(raw: &str) -> String {
    let raw = raw.trim().replace(['\r', '\n'], " ");
    if raw.is_empty() {
        return String::new();
    }
    // Logs ride along in crash reports: queries and fragments carry OAuth codes, reset links
    // and search terms, so only scheme, host and path are kept.
    if let Ok(mut url) = Url::parse(&raw) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_fragment(None);
        url.set_query(None);
        return cut(url.to_string(), 500);
    }
    cut(
        raw.split(['?', '#']).next().unwrap_or_default().to_string(),
        300,
    )
}

fn cut(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut n = max.min(text.len());
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    text.truncate(n);
    text.push_str("...");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_tracking_preserves_encoded_values() {
        let url = "https://example.com/search?q=a%26b&utm_source=x";
        assert_eq!(
            clean_tracking_url(url),
            "https://example.com/search?q=a%26b"
        );
    }

    #[test]
    fn clean_tracking_keeps_clean_url_same() {
        let url = "https://example.com/search?q=a%26b";
        assert_eq!(clean_tracking_url(url), url);
    }

    #[test]
    fn google_redirect_unwraps_only_on_google_hosts() {
        let target = "https://bank.example/login";
        assert_eq!(
            clean_tracking_url("https://www.google.com/url?q=https://bank.example/login"),
            target
        );
        for spoof in [
            "https://evilgoogle.com/url?q=https://bank.example/login",
            "http://google.com.evil.example/url?q=https://bank.example/login",
            "https://www.google.com/url?q=javascript:alert(1)",
            "https://www.google.com/url?q=file:///C:/Windows/win.ini",
            "https://www.google.com/url?q=neura://settings",
        ] {
            assert_eq!(clean_tracking_url(spoof), spoof);
        }
    }

    #[test]
    fn same_origin_compares_scheme_host_and_port() {
        assert!(same_origin(
            "https://a.example/x?y#z",
            "https://a.example:443/other"
        ));
        assert!(same_origin("file:///C:/a.pdf", "file:///C:/b.pdf"));
        assert!(!same_origin(
            "https://bank.example/",
            "https://evil.example/"
        ));
        assert!(!same_origin("https://a.example/", "http://a.example/"));
        assert!(!same_origin(
            "https://a.example/",
            "https://a.example:8443/"
        ));
        // wry hands "/" to the IPC handler when the page URL does not parse as an http::Uri.
        assert!(!same_origin("https://a.example/", "/"));
        assert!(!same_origin("file:///C:/a.html", "https://a.example/"));
        assert!(!same_origin(
            "file://server/share/a.html",
            "file:///C:/a.html"
        ));
        assert!(same_origin(
            "blob:https://a.example/1",
            "blob:https://a.example/1#x"
        ));
        assert!(!same_origin(
            "blob:https://bank.example/1",
            "blob:https://evil.example/2"
        ));
        assert!(!same_origin(
            "https://bank.example/",
            "blob:https://evil.example/2"
        ));
        assert!(same_origin("about:blank", "about:blank"));
        assert!(!same_origin("data:text/html,a", "data:text/html,b"));
    }

    #[test]
    fn log_url_keeps_no_secrets() {
        assert_eq!(
            log_url("https://u:p@a.example/cb?code=SECRET#access_token=SECRET"),
            "https://a.example/cb"
        );
        assert_eq!(log_url("not a url?token=SECRET"), "not a url");
    }

    #[test]
    fn clean_tracking_removes_empty_query_delimiter() {
        let url = "https://example.com/file.exe?utm_source=site";
        assert_eq!(clean_tracking_url(url), "https://example.com/file.exe");
    }

    #[test]
    fn dropped_links_are_web_urls_only() {
        for ok in [
            "https://example.com/a?b#c",
            "http://example.com",
            "example.com",
            " sub.example-site.co.uk/path?q=1 ",
        ] {
            assert!(is_droppable_link(ok), "{ok}");
        }
        for bad in [
            "file:///C:/Windows/win.ini",
            "file://attacker/share/x.png",
            "neura://settings",
            "javascript:alert(1)",
            "C:\\Windows\\win.ini",
            "\\\\attacker\\share",
            "localhost:3000",
            "1.2.3.4",
            "user:pw@example.com",
            "example",
            "",
        ] {
            assert!(!is_droppable_link(bad), "{bad}");
        }
    }
}
