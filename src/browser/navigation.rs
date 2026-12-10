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

    if !trimmed.contains(' ') && trimmed.contains('.') {
        let with_scheme = format!("https://{}", trimmed);
        if Url::parse(&with_scheme).is_ok() {
            return NavigationResult {
                url: with_scheme,
                is_search: false,
            };
        }
    }

    if trimmed.starts_with("localhost")
        || trimmed.starts_with("127.0.0.1")
        || trimmed.starts_with("0.0.0.0")
    {
        return NavigationResult {
            url: format!("http://{}", trimmed),
            is_search: false,
        };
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
}
