//! Per-document network observations. Only display fields and opaque tokens leave
//! this module for chrome. The upper half of the token space belongs to Rust.
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use url::Url;

pub const NETWORK: u32 = 1 << 31;
const LIMIT: usize = 160;

#[derive(Debug)]
pub struct Ambiguous;

struct Asset {
    token: u32,
    url: Url,
    signed_id: Option<String>,
    referrer: Option<String>,
    kind: &'static str,
}

#[derive(Default)]
pub struct Registry {
    entries: VecDeque<Asset>,
    bytes: usize,
}

pub fn kind(mime: &str) -> Option<&'static str> {
    let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
    if mime.contains("mpegurl") || mime == "application/dash+xml" {
        return Some("Stream");
    }
    match mime.as_str() {
        "video/mp2t" | "video/iso.segment" | "audio/iso.segment" => None,
        _ if mime.starts_with("video/") => Some("Video"),
        _ if mime.starts_with("audio/") => Some("Audio"),
        "image/png"
        | "image/jpeg"
        | "image/gif"
        | "image/avif"
        | "image/webp"
        | "image/bmp"
        | "image/x-icon"
        | "image/vnd.microsoft.icon" => Some("Image"),
        "application/octet-stream" | "binary/octet-stream" | "text/plain" | "" => Some("Unknown"),
        _ => None,
    }
}

// Used only for matching metadata, never to construct a transfer URL.
fn lookup_key(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{:x}", Sha256::digest(raw.as_bytes()))
}

fn segment(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    matches!(
        name.rsplit_once('.').map(|p| p.1),
        Some("m4s" | "ts" | "cmfa" | "cmfv" | "m4f" | "m4vfrag")
    ) || matches!(name, "init.mp4" | "init.m4a")
}

// Rotate only recognized signing fields. Asset IDs, quality and all other
// parameters stay part of the identity, even at a shared playback endpoint.
fn signed_identity(url: &Url) -> Option<String> {
    let signed = url.query_pairs().any(|(k, _)| {
        matches!(
            k.to_ascii_lowercase().as_str(),
            "signature" | "x-amz-signature" | "x-goog-signature"
        )
    });
    if !signed {
        return None;
    }
    let mut identity = url.clone();
    identity.set_query(None);
    identity
        .query_pairs_mut()
        .extend_pairs(url.query_pairs().filter(|(k, _)| {
            !matches!(
                k.to_ascii_lowercase().as_str(),
                "signature"
                    | "expires"
                    | "policy"
                    | "key-pair-id"
                    | "x-amz-signature"
                    | "x-amz-date"
                    | "x-amz-expires"
                    | "x-goog-signature"
                    | "x-goog-date"
                    | "x-goog-expires"
            )
        }));
    Some(identity.into())
}

impl Registry {
    #[cfg(test)]
    fn record(&mut self, raw: &str, kind: &'static str) {
        self.observe(raw, kind, String::new);
    }

    pub fn referrer(&self, url: &Url) -> Option<String> {
        self.entries
            .iter()
            .find(|e| e.url == *url)?
            .referrer
            .clone()
    }

    pub fn observe(
        &mut self,
        raw: &str,
        kind: &'static str,
        read_referrer: impl FnOnce() -> String,
    ) {
        if raw.len() > 16384 {
            return;
        }
        let Some(mut url) = super::trust::web_url(raw) else {
            return;
        };
        url.set_fragment(None);
        let path = url.path().to_ascii_lowercase();
        if segment(&path) {
            return;
        }
        let kind = match path.rsplit_once('.').map(|p| p.1) {
            Some("m3u8" | "m3u" | "mpd") => "Stream",
            Some("mp4" | "webm" | "mov" | "mkv" | "ogv") if kind == "Unknown" => "Video",
            Some("m4a" | "mp3" | "wav" | "flac" | "ogg" | "opus" | "aac") if kind == "Unknown" => {
                "Audio"
            }
            _ if kind == "Unknown" => return,
            _ => kind,
        };
        // Only retry with an origin that the browser already sent for this
        // exact URL. Never infer a top-level referrer for a third-party frame.
        let referrer = if matches!(kind, "Video" | "Audio") && url.scheme() == "https" {
            super::trust::origin(&read_referrer())
        } else {
            None
        };
        if let Some(first) = self
            .entries
            .front_mut()
            .filter(|e| e.url == url && e.kind == kind)
        {
            first.referrer = referrer;
            return;
        }
        let signed_id = signed_identity(&url);
        let previous = self
            .entries
            .iter()
            .position(|e| {
                e.url == url || (signed_id.is_some() && e.signed_id == signed_id && e.kind == kind)
            })
            .and_then(|i| self.entries.remove(i));
        if let Some(old) = &previous {
            self.bytes -= old.url.as_str().len();
        }
        while self.entries.len() >= LIMIT || self.bytes + url.as_str().len() > 512 * 1024 {
            let image = self.entries.iter().rposition(|e| e.kind == "Image");
            if image.is_none() && kind == "Image" {
                return;
            }
            let Some(old) = self.entries.remove(image.unwrap_or(self.entries.len() - 1)) else {
                break;
            };
            self.bytes -= old.url.as_str().len();
        }
        let token = previous.map(|old| old.token).unwrap_or_else(|| loop {
            let n = uuid::Uuid::new_v4().as_u128() as u32 | NETWORK;
            if !self.entries.iter().any(|e| e.token == n) {
                break n;
            }
        });
        self.bytes += url.as_str().len();
        self.entries.push_front(Asset {
            url,
            signed_id,
            referrer,
            kind,
            token,
        });
    }

    pub fn refreshed(&self, raw: &str) -> Option<String> {
        let identity = signed_identity(&super::trust::web_url(raw)?)?;
        self.entries
            .iter()
            .find(|e| e.signed_id.as_ref() == Some(&identity))
            .map(|e| e.url.to_string())
    }

    pub fn resolve(&self, token: u32) -> Option<(String, bool)> {
        self.entries
            .iter()
            .find(|e| e.token == token)
            .map(|e| (e.url.to_string(), e.kind == "Stream"))
    }

    // A blob with one player and one playlist in the same document can use
    // that exact manifest. Resource timing supplies the frame association.
    pub fn manifest(
        &self,
        resources: &Value,
        direct: Option<&str>,
    ) -> Result<Option<String>, Ambiguous> {
        if let Some(raw) = direct {
            return Ok(self
                .entries
                .iter()
                .find(|e| e.kind == "Stream" && e.url.as_str() == raw)
                .map(|e| e.url.to_string()));
        }
        let Some(resources) = resources.as_array() else {
            return Ok(None);
        };
        let keys: HashSet<_> = resources.iter().filter_map(Value::as_str).collect();
        let mut hits = self.entries.iter().filter(|e| {
            e.kind == "Stream"
                && (keys.contains(e.url.as_str())
                    || keys.contains(lookup_key(e.url.as_str()).as_str()))
        });
        let first = hits.next();
        if hits.next().is_some() {
            return Err(Ambiguous);
        }
        Ok(first.map(|e| e.url.to_string()))
    }

    pub fn catalog(&self, reply: &str) -> Value {
        if reply.len() > 512 * 1024 {
            return json!([]);
        }
        let rows: Vec<Value> = serde_json::from_str(reply).unwrap_or_default();
        let mut by_key = HashMap::new();
        for entry in &self.entries {
            let raw = entry.url.as_str();
            if raw.len() > 512 || entry.url.query().is_some() {
                by_key.insert(lookup_key(raw), entry);
            }
        }
        let mut seen: HashSet<&str> = rows
            .iter()
            .filter(|r| r["blocked"] == true)
            .filter_map(|r| r["url"].as_str())
            .collect();
        let mut list = vec![];
        for row in rows.iter().take(300) {
            let Some(raw) = row["url"].as_str() else {
                continue;
            };
            if !seen.insert(raw) {
                continue;
            }
            let entry = if raw.starts_with("sha256:") {
                by_key.get(raw).copied()
            } else {
                let Some(url) = super::trust::web_url(raw) else {
                    continue;
                };
                if segment(&url.path().to_ascii_lowercase()) {
                    continue;
                }
                self.entries.iter().find(|e| e.url == url)
            };
            // Page-provided references never get to claim a native token.
            if !row["token"]
                .as_f64()
                .is_some_and(|n| n >= 1.0 && n < NETWORK as f64 && n.fract() == 0.0)
            {
                continue;
            }
            let mut item = row.clone();
            item.as_object_mut().unwrap().remove("url");
            if let Some(e) = entry.filter(|e| e.kind == "Stream") {
                item["kind"] = json!("Stream");
                item["token"] = json!(e.token);
            }
            list.push(item);
        }
        for (key, entry) in &by_key {
            if seen.contains(key.as_str()) {
                seen.insert(entry.url.as_str());
            }
        }
        for entry in &self.entries {
            if !seen.insert(entry.url.as_str()) {
                continue;
            }
            let name = entry
                .url
                .path_segments()
                .and_then(|mut parts| parts.next_back())
                .filter(|s| !s.is_empty())
                .unwrap_or(entry.kind);
            list.push(json!({"token":entry.token,"kind":entry.kind,"host":entry.url.host_str(),"name":name.chars().take(160).collect::<String>()}));
        }
        list.sort_by_key(|e| match e["kind"].as_str() {
            Some("Stream") => 0,
            Some("Video") => 1,
            Some("Audio") => 2,
            _ => 3,
        });
        list.truncate(100);
        super::media_stream::catalog(&Value::Array(list).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_keys_deduplicate_and_preserve_player_restrictions() {
        let mut r = Registry::default();
        let raw = "https://cdn.test/media?token=private";
        r.record(raw, "Video");
        let row = json!({"token":17,"kind":"Video","name":"media","host":"cdn.test","url":lookup_key(raw)});
        let rows = r.catalog(&json!([row]).to_string());
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["token"].as_f64(), Some(17.0));
        assert_eq!(
            r.catalog(&json!([{"blocked":true,"url":lookup_key(raw)}]).to_string()),
            json!([])
        );
        r.record(raw, "Stream");
        assert_eq!(
            r.manifest(&json!([lookup_key(raw)]), None)
                .unwrap()
                .as_deref(),
            Some(raw)
        );
    }

    #[test]
    fn media_referrer_is_origin_only_and_never_inferred() {
        let mut r = Registry::default();
        let url = Url::parse("https://cdn.example/file").unwrap();
        r.observe(url.as_str(), "Video", || {
            "https://player.example/watch?id=private".into()
        });
        assert_eq!(r.referrer(&url).as_deref(), Some("https://player.example"));
        assert_eq!(r.referrer(&url.join("/another").unwrap()), None);
        r.record(url.as_str(), "Video");
        assert_eq!(r.referrer(&url), None);
        r.observe("https://cdn.example/seg.m4s", "Video", || {
            panic!("fragment header read")
        });
    }

    #[test]
    fn renewed_signatures_keep_the_selection_and_never_change_quality() {
        let mut r = Registry::default();
        let old = "https://media.test/file?id=123&q=720&Signature=expired&Expires=1";
        let fresh = "https://media.test/file?id=123&q=720&Signature=valid&Expires=2";
        r.record(old, "Video");
        let token = r.entries[0].token;
        r.record(fresh, "Video");
        r.record(
            "https://media.test/file?id=123&q=1080&Signature=other",
            "Video",
        );
        assert_eq!(r.entries.len(), 2);
        assert_eq!(r.resolve(token).unwrap().0, fresh);
        assert_eq!(r.refreshed(old).unwrap(), fresh);
    }

    #[test]
    fn filters_segments_and_groups_ranges_without_exposing_signed_queries() {
        let mut r = Registry::default();
        for _ in 0..4 {
            r.record("https://media.test/play?sig=abc", "Video");
        }
        r.record("https://media.test/segment.m4s", "Video");
        r.record("https://media.test/init.mp4", "Video");
        r.record("https://media.test/private", "Audio");
        r.record("https://media.test/stream", "Stream");
        let rows = r.catalog(r#"[{"url":"https://media.test/private","blocked":true}]"#);
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert!(!rows.to_string().contains("sig"));
        let token = rows[1]["token"].as_f64().unwrap() as u32;
        assert_eq!(
            r.resolve(token).unwrap().0,
            "https://media.test/play?sig=abc"
        );
        assert_eq!(
            r.manifest(&json!(["https://media.test/stream"]), None)
                .unwrap()
                .unwrap(),
            "https://media.test/stream"
        );
        r.record("https://media.test/two", "Stream");
        assert!(r
            .manifest(
                &json!(["https://media.test/stream", "https://media.test/two"]),
                None
            )
            .is_err());
        for i in 0..200 {
            r.record(&format!("https://img.test/{i}"), "Image");
        }
        assert!(r.entries.len() <= LIMIT && r.resolve(token).is_some());
    }
}
