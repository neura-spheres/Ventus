use url::Url;

pub struct NavigationResult {
    pub url: String,
    pub is_search: bool,
}

pub fn resolve_input(input: &str, search_engine_url: &str) -> NavigationResult {
    let trimmed = input.trim();

    if trimmed.is_empty() {
        return NavigationResult {
            url: "neura://newtab".to_string(),
            is_search: false,
        };
    }

    if trimmed.starts_with("neura://") {
        return NavigationResult {
            url: trimmed.to_string(),
            is_search: false,
        };
    }

    if let Ok(url) = Url::parse(trimmed) {
        // `data:` is limited to images: whole pages in one are a phishing trick Chromium blocks too.
        let image_data = url.scheme() == "data" && url.path().starts_with("image/");
        if matches!(url.scheme(), "http" | "https" | "file" | "blob") || image_data {
            return NavigationResult {
                url: trimmed.to_string(),
                is_search: false,
            };
        }
    }

    if let Some(url) = file_url(trimmed) {
        return NavigationResult {
            url,
            is_search: false,
        };
    }

    // Like Chromium, typed IPs and localhost default to http: they rarely have a valid cert.
    // HTTPS-Only mode still upgrades them later when it is on.
    if !trimmed.contains(' ') {
        let with_http = format!("http://{trimmed}");
        if let Ok(url) = Url::parse(&with_http) {
            let host = url.host_str().unwrap_or("");
            // Bracketed IPv6 is unambiguous even when Url::parse canonicalizes zeroes;
            // IPv4/localhost require literal host prefix so "1.5" is not treated as 1.0.0.5.
            let local = matches!(url.host(), Some(url::Host::Ipv6(_)))
                || ((matches!(url.host(), Some(url::Host::Ipv4(_))) || host == "localhost")
                    && trimmed.to_ascii_lowercase().starts_with(host));
            if local {
                return NavigationResult {
                    url: with_http,
                    is_search: false,
                };
            }
        }
    }

    if !trimmed.contains(' ') && trimmed.contains('.') {
        let with_scheme = format!("https://{}", trimmed);
        if Url::parse(&with_scheme).is_ok() {
            return NavigationResult {
                url: with_scheme,
                is_search: false,
            };
        }
    }

    let query = urlencoding_encode(trimmed);
    let search_url = search_engine_url.replace("{query}", &query);
    NavigationResult {
        url: search_url,
        is_search: true,
    }
}

fn file_url(input: &str) -> Option<String> {
    let input = input.trim().trim_matches('"');
    if input.is_empty() {
        return None;
    }
    let path = std::path::PathBuf::from(input);
    if !path.is_absolute() || !path.exists() {
        return None;
    }
    Url::from_file_path(path).ok().map(|url| url.to_string())
}

fn urlencoding_encode(input: &str) -> String {
    let mut result = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                result.push(byte as char);
            }
            b' ' => result.push('+'),
            b => result.push_str(&format!("%{:02X}", b)),
        }
    }
    result
}

pub fn normalize_url(url: &str) -> String {
    let url = url.trim();
    if url.starts_with("neura://") || url.starts_with("about:") || url.starts_with("data:") {
        return url.to_string();
    }
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") {
        return url.to_string();
    }
    format!("https://{}", url)
}

pub fn extract_domain(url: &str) -> String {
    if let Ok(parsed) = Url::parse(url) {
        return parsed.host_str().unwrap_or(url).to_string();
    }
    url.to_string()
}

pub fn is_neura_url(url: &str) -> bool {
    url.starts_with("neura://")
}

#[cfg(test)]
mod tests {
    use super::resolve_input;

    #[test]
    fn opens_page_made_images_instead_of_searching() {
        let search = "https://www.google.com/search?q={query}";
        for url in [
            "blob:https://web.whatsapp.com/a8710dea-0145-4302-b87a-7ffcf4f0eb2b",
            "data:image/png;base64,iVBORw0KGgo=",
        ] {
            let result = resolve_input(url, search);
            assert_eq!(result.url, url);
            assert!(!result.is_search);
        }
        assert!(resolve_input("data:text/html,<h1>hi</h1>", search).is_search);
    }

    #[test]
    fn typed_ips_and_localhost_default_to_http() {
        let search = "https://www.google.com/search?q={query}";
        for input in [
            "192.168.1.1",
            "10.0.0.5:8080/admin",
            "127.0.0.1:3000",
            "[::1]:8080",
            "[2001:0db8::1]",
            "[2001:0db8::1]:8080/path",
            "localhost",
            "LOCALHOST:5173",
        ] {
            assert_eq!(resolve_input(input, search).url, format!("http://{input}"));
        }
        assert_eq!(
            resolve_input("example.com", search).url,
            "https://example.com"
        );
        assert_eq!(resolve_input("1.5", search).url, "https://1.5");
        assert!(resolve_input("hello", search).is_search);
        assert_eq!(
            resolve_input("https://192.168.1.1", search).url,
            "https://192.168.1.1"
        );
    }
}
