use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::storage::{repositories, settings_store};

const MODEL_KEY: &str = "omnibox_model";
const NUM_FEATURES: usize = 6;
const LEARN_RATE: f64 = 0.18;
const WEIGHT_CLAMP: f64 = 6.0;
const ASSOC_LIMIT: i64 = 800;
const CAND_POOL: usize = 60;
const REC_POOL: usize = 1000;
const TREND_LIMIT: usize = 3;
const QUERY_LIMIT: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub w: Vec<f64>,
    pub b: f64,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            w: vec![1.4, 2.2, 1.0, 2.6, 1.6, 0.8],
            b: -1.2,
        }
    }
}

impl Model {
    fn ready(&mut self) {
        if self.w.len() != NUM_FEATURES {
            *self = Model::default();
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub kind: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sub: String,
    /// True when the site is user-pinned (always shown at the top of recommendations).
    pub pinned: bool,
    /// True when the site is user-blocked ("don't recommend"); only ever set on typed
    /// results (blocked sites are dropped from recommendations) so the menu can offer undo.
    pub blocked: bool,
}

/// User overrides for the recommendation list, keyed by site (host:port).
#[derive(Debug, Clone, Default)]
struct Prefs {
    pinned: HashSet<String>,
    blocked: HashSet<String>,
}

fn load_prefs(conn: &Connection) -> Prefs {
    let mut prefs = Prefs::default();
    let Ok(mut stmt) = conn.prepare("SELECT site, pinned, blocked FROM omnibox_prefs") else {
        return prefs;
    };
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    });
    let Ok(rows) = rows else {
        return prefs;
    };
    for (site, pinned, blocked) in rows.flatten() {
        if pinned != 0 {
            prefs.pinned.insert(site.clone());
        }
        if blocked != 0 {
            prefs.blocked.insert(site);
        }
    }
    prefs
}

/// Set or clear the pin / block flag for the site that `url` belongs to. `None` leaves
/// the corresponding flag untouched. Rows that end up all-default are pruned.
pub fn set_pref(conn: &Connection, url: &str, pinned: Option<bool>, blocked: Option<bool>) {
    let Some(site) = site_key(url) else {
        return;
    };
    let now = now_ms();
    let _ = conn.execute(
        "INSERT INTO omnibox_prefs(site, pinned, blocked, updated_at) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(site) DO UPDATE SET
            pinned = COALESCE(?5, pinned),
            blocked = COALESCE(?6, blocked),
            updated_at = ?4",
        params![
            site,
            pinned.unwrap_or(false) as i64,
            blocked.unwrap_or(false) as i64,
            now,
            pinned.map(|b| b as i64),
            blocked.map(|b| b as i64),
        ],
    );
    let _ = conn.execute(
        "DELETE FROM omnibox_prefs WHERE pinned = 0 AND blocked = 0",
        [],
    );
}

/// The site key (host:port, `www.` stripped) for a url, or None if it is not http(s).
pub fn site_key(url: &str) -> Option<String> {
    site_parts(url).map(|(key, _, _)| key)
}

/// Auth / utility hosts that should never surface as a "most-visited" recommendation
/// (their root is a login/account page, not a destination people deliberately go to).
fn is_junk_host(host: &str) -> bool {
    let h = host.trim_start_matches("www.").to_lowercase();
    if h.is_empty() {
        return false;
    }
    let first = h.split('.').next().unwrap_or("");
    if matches!(
        first,
        "account"
            | "accounts"
            | "auth"
            | "id"
            | "identity"
            | "idp"
            | "idsrv"
            | "login"
            | "logout"
            | "oauth"
            | "openid"
            | "register"
            | "secure"
            | "signin"
            | "signon"
            | "signup"
            | "sso"
    ) {
        return true;
    }
    h.contains(".auth.") || h.contains(".login.") || h.contains(".sso.") || h.contains(".account.")
}

#[derive(Debug, Clone, Default)]
pub struct Trend {
    pub title: String,
    pub traffic: i64,
    pub traffic_label: String,
    pub source: String,
    pub context: String,
    pub published: i64,
}

pub fn load(conn: &Connection) -> Model {
    let mut model: Model = settings_store::get(conn, MODEL_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    model.ready();
    model
}

fn save(conn: &Connection, model: &Model) {
    let _ = settings_store::set(conn, MODEL_KEY, model);
}

struct Assoc {
    prefix: String,
    url: String,
    picks: i64,
}

fn load_assoc(conn: &Connection) -> Vec<Assoc> {
    let Ok(mut stmt) = conn.prepare("SELECT prefix, url, picks FROM omnibox_learn") else {
        return Vec::new();
    };
    let rows = stmt.query_map([], |row| {
        Ok(Assoc {
            prefix: row.get(0)?,
            url: row.get(1)?,
            picks: row.get(2)?,
        })
    });
    let Ok(rows) = rows else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

struct Learned {
    q_assoc: std::collections::HashMap<String, i64>,
    host_picks: std::collections::HashMap<String, i64>,
    total_picks: i64,
}

fn digest(assoc: &[Assoc], q: &str) -> Learned {
    let mut q_assoc = std::collections::HashMap::new();
    let mut host_picks = std::collections::HashMap::new();
    let mut total_picks = 0;
    for a in assoc {
        total_picks += a.picks;
        let host = host_of(&a.url);
        if !host.is_empty() {
            *host_picks.entry(host).or_insert(0) += a.picks;
        }
        if prefix_matches(&a.prefix, q) {
            let weight = if a.prefix == q { 2 } else { 1 };
            *q_assoc.entry(a.url.clone()).or_insert(0) += a.picks * weight;
        }
    }
    Learned {
        q_assoc,
        host_picks,
        total_picks,
    }
}

fn prefix_matches(prefix: &str, q: &str) -> bool {
    if !q.is_empty() && prefix == q {
        return true;
    }
    if prefix.len() < 2 || q.len() < 2 {
        return false;
    }
    prefix.starts_with(q) || q.starts_with(prefix)
}

pub fn can_fetch_queries(q: &str) -> bool {
    let q = q.trim();
    q.len() >= 2 && q.len() <= 200 && !q.contains("://") && (q.contains(' ') || !q.contains('.'))
}

pub async fn fetch_queries(
    client: &reqwest::Client,
    engine: &str,
    q: &str,
    region: &str,
) -> Result<Vec<String>> {
    if engine != "google" || !can_fetch_queries(q) {
        return Ok(Vec::new());
    }
    let url = query_url(q, region)?;
    let json = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json::<serde_json::Value>()
        .await?;
    Ok(parse_queries(&json, q))
}

fn favicon_http_client() -> Result<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .user_agent(crate::version::USER_AGENT)
        .timeout(std::time::Duration::from_secs(8))
        .pool_idle_timeout(std::time::Duration::from_secs(60))
        .build()?;
    Ok(CLIENT.get_or_init(|| client))
}

pub async fn fetch_favicon_data_uri(raw: &str, page_url: &str) -> Result<String> {
    let url = url::Url::parse(raw)?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(anyhow::anyhow!("bad scheme"));
    }
    let client = favicon_http_client()?;
    let mut req = client.get(url);
    if page_url.starts_with("http") {
        req = req.header(reqwest::header::REFERER, page_url);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(anyhow::anyhow!("http {}", resp.status().as_u16()));
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = resp.bytes().await?;
    if bytes.is_empty() || bytes.len() > 262_144 {
        return Err(anyhow::anyhow!("bad size"));
    }
    let mime = favicon_mime(&bytes, &ct)?;
    Ok(format!("data:{};base64,{}", mime, STANDARD.encode(&bytes)))
}

fn favicon_mime(bytes: &[u8], content_type: &str) -> Result<&'static str> {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match ct.as_str() {
        "image/png" => return Ok("image/png"),
        "image/jpeg" | "image/jpg" => return Ok("image/jpeg"),
        "image/gif" => return Ok("image/gif"),
        "image/webp" => return Ok("image/webp"),
        "image/x-icon" | "image/vnd.microsoft.icon" => return Ok("image/x-icon"),
        "image/svg+xml" if looks_like_svg(bytes) => return Ok("image/svg+xml"),
        _ => {}
    }
    match image::guess_format(bytes)? {
        image::ImageFormat::Png => Ok("image/png"),
        image::ImageFormat::Jpeg => Ok("image/jpeg"),
        image::ImageFormat::Gif => Ok("image/gif"),
        image::ImageFormat::WebP => Ok("image/webp"),
        image::ImageFormat::Ico => Ok("image/x-icon"),
        _ => Err(anyhow::anyhow!("bad image")),
    }
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]).to_ascii_lowercase();
    prefix.contains("<svg")
}

fn query_url(q: &str, region: &str) -> Result<url::Url> {
    let mut url = url::Url::parse("https://suggestqueries.google.com/complete/search")?;
    let region = region.trim().to_uppercase();
    let valid_region = region.len() == 2 && region.chars().all(|c| c.is_ascii_uppercase());
    let mut pairs = url.query_pairs_mut();
    pairs.append_pair("client", "firefox");
    pairs.append_pair("q", q.trim());
    if valid_region {
        pairs.append_pair("gl", &region);
    }
    drop(pairs);
    Ok(url)
}

fn parse_queries(json: &serde_json::Value, q: &str) -> Vec<String> {
    let Some(items) = json.get(1).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let key = q.trim().to_lowercase();
    let mut seen = HashSet::new();
    items
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .filter(|v| {
            let lower = v.to_lowercase();
            lower != key && lower.starts_with(&key) && seen.insert(lower)
        })
        .take(QUERY_LIMIT)
        .map(str::to_string)
        .collect()
}

struct Cand {
    url: String,
    title: String,
    visits: i64,
    last: i64,
    kind: &'static str,
    traffic: i64,
    rank: usize,
    sub: String,
}

fn history_site_cands(conn: &Connection, q: &str) -> Vec<Cand> {
    let pool = if q.is_empty() {
        REC_POOL
    } else {
        CAND_POOL * 5
    };
    let rows = repositories::history_candidates(conn, q, pool).unwrap_or_default();
    site_cands(rows, q.is_empty())
}

fn site_cands(rows: Vec<repositories::HistoryCandidate>, _recs: bool) -> Vec<Cand> {
    let mut sites: HashMap<String, Cand> = HashMap::new();
    for h in rows {
        let Some((key, url, host)) = site_parts(&h.url) else {
            continue;
        };
        if let Some(c) = sites.get_mut(&key) {
            c.visits += h.visits;
            c.last = c.last.max(h.last);
            continue;
        }
        sites.insert(
            key,
            Cand {
                url,
                title: String::new(),
                visits: h.visits,
                last: h.last,
                kind: "site",
                traffic: 0,
                rank: 0,
                sub: host,
            },
        );
    }
    sites.into_values().collect()
}

fn site_cand_for(conn: &Connection, url: &str, now: i64) -> Cand {
    let Some((key, site_url, host)) = site_parts(url) else {
        return raw_cand(url, now);
    };
    let rows = repositories::history_candidates_for_host(conn, &host, 300).unwrap_or_default();
    let mut visits = 0i64;
    let mut last = 0i64;
    let mut found = false;
    for h in rows {
        if site_parts(&h.url).map(|p| p.0 == key).unwrap_or(false) {
            visits += h.visits;
            last = last.max(h.last);
            found = true;
        }
    }
    Cand {
        url: site_url,
        title: String::new(),
        visits: if found { visits } else { 0 },
        last: if found { last } else { now },
        kind: "site",
        traffic: 0,
        rank: 0,
        sub: host,
    }
}

fn raw_cand(url: &str, now: i64) -> Cand {
    Cand {
        url: url.to_string(),
        title: url.to_string(),
        visits: 0,
        last: now,
        kind: if looks_like_url(url) {
            "site"
        } else {
            "search"
        },
        traffic: 0,
        rank: 0,
        sub: String::new(),
    }
}

pub fn suggest(
    conn: &Connection,
    model: &Model,
    raw_q: &str,
    trends: &[Trend],
    limit: usize,
) -> Vec<Suggestion> {
    let q = raw_q.trim().to_lowercase();
    let prefs = load_prefs(conn);

    // Empty query = the "Recommendations for you" list. Rank purely by frecency so the
    // genuinely most-visited sites win, drop auth/utility hosts and blocked sites, and
    // float pinned sites to the very top.
    if q.is_empty() {
        return recommend(conn, &prefs, limit);
    }

    let assoc = load_assoc(conn);
    let learned = digest(&assoc, &q);

    let mut cands = history_site_cands(conn, &q);
    add_trends(&mut cands, trends, &q);

    let mut seen: HashSet<String> = cands.iter().map(|c| url_key(&c.url)).collect();
    let now = now_ms();
    for url in learned.q_assoc.keys() {
        let key = url_key(url);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        cands.push(site_cand_for(conn, url, now));
    }

    let mut out: Vec<Suggestion> = cands
        .iter()
        .map(|c| {
            let f = features(&q, c, &learned, now);
            let base = sigmoid(dot(&model.w, &f) + model.b);
            let key = if c.kind == "site" && !c.sub.is_empty() {
                Some(c.sub.as_str())
            } else {
                None
            };
            let owned_key;
            let key_ref = match key {
                Some(k) => Some(k),
                None => {
                    owned_key = site_key(&c.url);
                    owned_key.as_deref()
                }
            };
            let pinned = key_ref.map(|k| prefs.pinned.contains(k)).unwrap_or(false);
            let blocked = key_ref.map(|k| prefs.blocked.contains(k)).unwrap_or(false);
            Suggestion {
                url: c.url.clone(),
                title: c.title.clone(),
                kind: c.kind.to_string(),
                score: (base + trend_boost(&q, c, now)).min(0.999),
                favicon: None,
                sub: c.sub.clone(),
                pinned,
                blocked,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut final_items = uniq(out, limit);
    populate_favicons(conn, &mut final_items);
    final_items
}

/// Frecency-forward recommendation list for the empty omnibox. Total visit count is the
/// dominant signal (so the most-visited site wins), softened by recency and learned
/// host affinity. Pinned sites sort first; blocked + auth/utility hosts are dropped.
fn recommend(conn: &Connection, prefs: &Prefs, limit: usize) -> Vec<Suggestion> {
    let now = now_ms();
    let learned = digest(&load_assoc(conn), "");
    let mut cands = history_site_cands(conn, "");

    // A pinned site must show even when it has little or no history.
    let mut keys: HashSet<String> = cands
        .iter()
        .filter_map(|c| {
            if c.kind == "site" && !c.sub.is_empty() {
                Some(c.sub.clone())
            } else {
                site_key(&c.url)
            }
        })
        .collect();
    for site in &prefs.pinned {
        if keys.insert(site.clone()) {
            cands.push(site_cand_for(conn, &format!("https://{site}/"), now));
        }
    }

    let mut scored: Vec<(bool, f64, Suggestion)> = Vec::with_capacity(cands.len());
    for c in &cands {
        let owned_key;
        let key: &str = if c.kind == "site" && !c.sub.is_empty() {
            &c.sub
        } else {
            let Some(k) = site_key(&c.url) else {
                continue;
            };
            owned_key = k;
            &owned_key
        };
        let pinned = prefs.pinned.contains(key);
        if !pinned && (prefs.blocked.contains(key) || is_junk_host(key)) {
            continue;
        }
        let score = rec_score(c, now, &learned);
        scored.push((
            pinned,
            score,
            Suggestion {
                url: c.url.clone(),
                title: c.title.clone(),
                kind: c.kind.to_string(),
                score,
                favicon: None,
                sub: c.sub.clone(),
                pinned,
                blocked: false,
            },
        ));
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut final_items = uniq(scored.into_iter().map(|(_, _, s)| s).collect(), limit);
    populate_favicons(conn, &mut final_items);
    final_items
}

fn populate_favicons(conn: &Connection, items: &mut [Suggestion]) {
    if items.is_empty() {
        return;
    }
    let hosts: Vec<Option<String>> = items
        .iter()
        .map(|s| {
            if s.kind == "site" && !s.sub.is_empty() {
                Some(s.sub.clone())
            } else {
                site_parts(&s.url).map(|(_, _, h)| h)
            }
        })
        .collect();
    let icons =
        repositories::favicons_for_domains(conn, hosts.iter().flatten().map(String::as_str));
    if icons.is_empty() {
        return;
    }
    for (item, host) in items.iter_mut().zip(hosts.iter()) {
        if let Some(h) = host {
            if let Some(icon) = icons.get(h) {
                item.favicon = Some(icon.clone());
            }
        }
    }
}

fn rec_score(c: &Cand, now: i64, learned: &Learned) -> f64 {
    let age_days = ((now - c.last).max(0) as f64) / 86_400_000.0;
    let visits = (c.visits.max(0) as f64).ln_1p();
    let recency = (-age_days / 21.0).exp();
    let host = host_of(&c.url);
    let affinity = if learned.total_picks > 0 && !host.is_empty() {
        *learned.host_picks.get(&host).unwrap_or(&0) as f64 / learned.total_picks as f64
    } else {
        0.0
    };
    visits * (0.6 + 0.4 * recency) + affinity * 3.0
}

fn load_favicons(conn: &Connection) -> HashMap<String, String> {
    repositories::all_favicons(conn).unwrap_or_default()
}

fn cand_favicon(c: &Cand, icons: &HashMap<String, String>) -> Option<String> {
    favicon_for_site(&c.url, icons)
}

fn favicon_for_site(url: &str, icons: &HashMap<String, String>) -> Option<String> {
    let (_, _, host) = site_parts(url)?;
    icons
        .get(&host)
        .cloned()
        .or_else(|| icons.get(&format!("www.{host}")).cloned())
}

pub fn learn(conn: &Connection, model: &mut Model, raw_q: &str, chosen: &str, shown: &[String]) {
    let q = raw_q.trim().to_lowercase();
    if chosen.is_empty() {
        return;
    }
    model.ready();
    let assoc = load_assoc(conn);
    let learned = digest(&assoc, &q);
    let now = now_ms();

    step(model, &q, chosen, 1.0, &learned, conn, now);
    for url in shown {
        if url == chosen {
            continue;
        }
        step(model, &q, url, 0.0, &learned, conn, now);
    }
    save(conn, model);
    record_pick(conn, &q, chosen, now);
}

/// Remove all learned `(prefix, url)` omnibox associations (used when clearing history).
pub fn clear_learned(conn: &Connection) {
    let _ = conn.execute("DELETE FROM omnibox_learn", []);
}

/// Remove learned `(prefix, url)` omnibox associations for URLs / sites that no longer
/// have any remaining rows in browsing history.
pub fn prune_learned_urls(conn: &Connection, deleted_urls: &[String]) {
    if deleted_urls.is_empty() {
        return;
    }
    let mut orphaned_urls: HashSet<String> = HashSet::new();
    let mut host_candidates_cache: HashMap<String, Vec<repositories::HistoryCandidate>> =
        HashMap::new();
    let mut checked_sites: HashSet<String> = HashSet::new();
    let mut orphaned_sites: HashSet<String> = HashSet::new();
    for raw in deleted_urls {
        let key_url = url_key(raw);
        if let Some((site_k, _, host)) = site_parts(raw) {
            let cands = host_candidates_cache
                .entry(host.clone())
                .or_insert_with(|| {
                    repositories::history_candidates_for_host(conn, &host, 300).unwrap_or_default()
                });
            let still_has_url = cands.iter().any(|h| url_key(&h.url) == key_url);
            if !still_has_url {
                orphaned_urls.insert(key_url);
            }
            if checked_sites.insert(site_k.clone())
                && !cands
                    .iter()
                    .any(|h| site_parts(&h.url).map(|p| p.0 == site_k).unwrap_or(false))
            {
                orphaned_sites.insert(site_k);
            }
        } else {
            let still_has_url = conn
                .query_row(
                    "SELECT 1 FROM history WHERE url = ?1 LIMIT 1",
                    params![raw],
                    |_| Ok(()),
                )
                .is_ok();
            if !still_has_url {
                orphaned_urls.insert(key_url);
            }
        }
    }
    if orphaned_urls.is_empty() && orphaned_sites.is_empty() {
        return;
    }

    let urls_to_delete: HashSet<String> = load_assoc(conn)
        .into_iter()
        .filter(|a| {
            orphaned_urls.contains(&url_key(&a.url))
                || site_key(&a.url).is_some_and(|k| orphaned_sites.contains(&k))
        })
        .map(|a| a.url)
        .collect();
    if urls_to_delete.is_empty() {
        return;
    }
    let Ok(tx) = conn.unchecked_transaction() else {
        return;
    };
    for url in urls_to_delete {
        let _ = tx.execute("DELETE FROM omnibox_learn WHERE url = ?1", params![url]);
    }
    let _ = tx.commit();
}

fn step(
    model: &mut Model,
    q: &str,
    url: &str,
    label: f64,
    learned: &Learned,
    conn: &Connection,
    now: i64,
) {
    let cand = site_cand_for(conn, url, now);
    let f = features(q, &cand, learned, now);
    let p = sigmoid(dot(&model.w, &f) + model.b);
    let g = LEARN_RATE * (label - p);
    for i in 0..NUM_FEATURES {
        model.w[i] = (model.w[i] + g * f[i]).clamp(-WEIGHT_CLAMP, WEIGHT_CLAMP);
    }
    model.b = (model.b + g).clamp(-WEIGHT_CLAMP, WEIGHT_CLAMP);
}

fn add_trends(cands: &mut Vec<Cand>, trends: &[Trend], q: &str) {
    let mut seen = HashSet::new();
    let mut added = 0;
    let q_parts: Vec<&str> = q.split_whitespace().collect();
    for (i, t) in trends.iter().enumerate() {
        if added >= TREND_LIMIT {
            return;
        }
        let title = t.title.trim();
        if title.is_empty() || !trend_matches_parts(&q_parts, title, &t.context, &t.source) {
            continue;
        }
        let key = title.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        let mut sub = if !t.context.is_empty() {
            t.context.clone()
        } else if t.traffic_label.is_empty() {
            "People are searching this".to_string()
        } else {
            format!("{} searches", t.traffic_label)
        };
        if !t.source.is_empty() && !sub.contains(&t.source) {
            sub = format!("{sub} · {}", t.source);
        }
        cands.push(Cand {
            url: title.to_string(),
            title: title.to_string(),
            visits: 0,
            last: t.published,
            kind: "trend",
            traffic: t.traffic,
            rank: i,
            sub,
        });
        added += 1;
    }
}

fn trend_matches(q: &str, title: &str, sub: &str, source: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    let parts: Vec<&str> = q.split_whitespace().collect();
    trend_matches_parts(&parts, title, sub, source)
}

fn trend_matches_parts(parts: &[&str], title: &str, sub: &str, source: &str) -> bool {
    if parts.is_empty() {
        return true;
    }
    let text = format!("{title} {sub} {source}").to_lowercase();
    parts.iter().all(|p| text.contains(p))
}

fn record_pick(conn: &Connection, q: &str, url: &str, now: i64) {
    let Ok(tx) = conn.unchecked_transaction() else {
        return;
    };
    let _ = tx.execute(
        "INSERT INTO omnibox_learn(prefix, url, picks, last_pick) VALUES(?1, ?2, 1, ?3)
         ON CONFLICT(prefix, url) DO UPDATE SET picks = picks + 1, last_pick = ?3",
        params![q, url, now],
    );
    let count: i64 = tx
        .query_row("SELECT COUNT(*) FROM omnibox_learn", [], |r| r.get(0))
        .unwrap_or(0);
    if count > ASSOC_LIMIT {
        let _ = tx.execute(
            "DELETE FROM omnibox_learn WHERE rowid NOT IN (
                SELECT rowid FROM omnibox_learn ORDER BY picks DESC, last_pick DESC LIMIT ?1
            )",
            params![ASSOC_LIMIT],
        );
    }
    let _ = tx.commit();
}

fn features(q: &str, c: &Cand, learned: &Learned, now: i64) -> [f64; NUM_FEATURES] {
    let bare = strip_scheme(&c.url);
    let host = host_of(&c.url);
    let title_l = c.title.to_lowercase();
    let age_days = ((now - c.last).max(0) as f64) / 86_400_000.0;
    let rec_w = if q.is_empty() {
        recommend_weight(&host)
    } else {
        1.0
    };

    let prefix_hit = !q.is_empty() && (bare.starts_with(q) || host.starts_with(q));
    let substr_hit = !q.is_empty() && !prefix_hit && (bare.contains(q) || title_l.contains(q));
    let host_affinity = if learned.total_picks > 0 && !host.is_empty() {
        *learned.host_picks.get(&host).unwrap_or(&0) as f64 / learned.total_picks as f64
    } else {
        0.0
    };

    [
        norm(c.visits as f64 * 0.5 * rec_w),
        if prefix_hit { 1.0 } else { 0.0 },
        if substr_hit { 1.0 } else { 0.0 },
        norm(*learned.q_assoc.get(&c.url).unwrap_or(&0) as f64 * 1.5),
        host_affinity,
        (-age_days / 7.0).exp() * rec_w,
    ]
}

fn recommend_weight(host: &str) -> f64 {
    let h = host.trim_start_matches("www.").to_lowercase();
    if h.is_empty() {
        return 1.0;
    }
    let first = h.split('.').next().unwrap_or("");
    if matches!(
        first,
        "account"
            | "accounts"
            | "auth"
            | "id"
            | "identity"
            | "login"
            | "oauth"
            | "secure"
            | "signin"
            | "sso"
    ) {
        return 0.18;
    }
    if h.contains(".auth.") || h.contains(".login.") || h.contains(".sso.") {
        return 0.18;
    }
    1.0
}

fn dot(w: &[f64], f: &[f64; NUM_FEATURES]) -> f64 {
    w.iter().zip(f.iter()).map(|(a, b)| a * b).sum()
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

fn norm(x: f64) -> f64 {
    x / (1.0 + x)
}

fn trend_boost(q: &str, c: &Cand, now: i64) -> f64 {
    if c.kind != "trend" {
        return 0.0;
    }
    let title = c.title.to_lowercase();
    let traffic = norm((c.traffic.max(0) as f64).ln_1p() * 0.8);
    let age_days = ((now - c.last).max(0) as f64) / 86_400_000.0;
    let fresh = (-age_days / 2.0).exp();
    let rank = 1.0 / (1.0 + c.rank as f64 * 0.16);
    let hit = if q.is_empty() {
        0.08
    } else if title.starts_with(q) {
        0.36
    } else if trend_matches(q, &title, &c.sub, "") {
        0.28
    } else {
        0.0
    };
    hit + traffic * 0.1 + fresh * 0.08 + rank * 0.08
}

fn uniq(items: Vec<Suggestion>, limit: usize) -> Vec<Suggestion> {
    let mut out = Vec::with_capacity(limit);
    let mut urls = HashSet::with_capacity(limit * 2);
    let mut rows = HashSet::with_capacity(limit * 2);
    for item in items {
        let uk = url_key(&item.url);
        let rk = row_key(&item, &uk);
        if urls.contains(&uk) || rows.contains(&rk) {
            continue;
        }
        urls.insert(uk);
        rows.insert(rk);
        out.push(item);
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn row_key(s: &Suggestion, uk: &str) -> String {
    if s.kind == "search" || s.kind == "trend" {
        return format!("search:{}", s.url.trim().to_lowercase());
    }
    let title = s.title.trim();
    if !title.is_empty() {
        let host = if !s.sub.is_empty() {
            s.sub.as_str()
        } else {
            ""
        };
        if !host.is_empty() {
            return format!("site:{host}:{}", title.to_lowercase());
        }
        let parsed_host = host_of(&s.url);
        if !parsed_host.is_empty() {
            return format!("site:{parsed_host}:{}", title.to_lowercase());
        }
    }
    uk.to_string()
}

fn url_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(url) = url::Url::parse(trimmed) else {
        let lower = trimmed.trim_end_matches('/').to_lowercase();
        return lower.trim_start_matches("www.").to_string();
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        let lower = trimmed.trim_end_matches('/').to_lowercase();
        return lower.trim_start_matches("www.").to_string();
    }
    let host = url.host_str().unwrap_or("").to_lowercase();
    let host = host.trim_start_matches("www.");
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = url.path().trim_end_matches('/');
    let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
    format!("{host}{port}{path}{query}")
}

fn site_parts(raw: &str) -> Option<(String, String, String)> {
    let trimmed = raw.trim();
    let url = if looks_like_url(trimmed) && !trimmed.contains("://") {
        url::Url::parse(&format!("https://{trimmed}")).ok()?
    } else {
        url::Url::parse(trimmed).ok()?
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?.trim_start_matches("www.").to_lowercase();
    if host.is_empty() {
        return None;
    }
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let key = format!("{host}{port}");
    let site_url = format!("{}://{key}/", url.scheme());
    Some((key, site_url, host))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn looks_like_url(s: &str) -> bool {
    s.contains("://") || (!s.contains(' ') && s.contains('.'))
}

fn strip_scheme(url: &str) -> String {
    let lower = url.to_lowercase();
    let no_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    no_scheme
        .strip_prefix("www.")
        .unwrap_or(no_scheme)
        .to_string()
}

fn host_of(url: &str) -> String {
    if !looks_like_url(url) {
        return String::new();
    }
    let bare = strip_scheme(url);
    bare.split(['/', '?', '#']).next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_google_query_completions() {
        let json = serde_json::json!([
            "bioinformatika",
            [
                "bioinformatika",
                "bioinformatika ipb",
                "Bioinformatika IPB",
                "bioinformatika kerja apa",
                "unrelated"
            ]
        ]);
        assert_eq!(
            parse_queries(&json, "bioinformatika"),
            vec!["bioinformatika ipb", "bioinformatika kerja apa"]
        );
    }

    #[test]
    fn query_fetch_rejects_addresses() {
        assert!(can_fetch_queries("bioinformatika"));
        assert!(can_fetch_queries("bioinformatika kerja"));
        assert!(!can_fetch_queries("g"));
        assert!(!can_fetch_queries("example.com"));
        assert!(!can_fetch_queries("https://example.com"));
    }

    #[test]
    fn prefix_match_keeps_exact_short_queries() {
        assert!(prefix_matches("a", "a"));
        assert!(!prefix_matches("ab", "a"));
        assert!(prefix_matches("bio", "bioin"));
    }

    #[test]
    fn query_url_uses_saved_region() {
        let url = query_url("bio informatika", "id").unwrap();
        let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(params.get("client").map(String::as_str), Some("firefox"));
        assert_eq!(params.get("q").map(String::as_str), Some("bio informatika"));
        assert_eq!(params.get("gl").map(String::as_str), Some("ID"));
    }

    #[test]
    fn suggest_reuses_related_prefix_pick() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );
            CREATE TABLE omnibox_learn (
                prefix TEXT NOT NULL,
                url TEXT NOT NULL,
                picks INTEGER NOT NULL DEFAULT 0,
                last_pick INTEGER NOT NULL,
                PRIMARY KEY (prefix, url)
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO omnibox_learn(prefix, url, picks, last_pick) VALUES(?1, ?2, 3, ?3)",
            params!["bio", "bioinformatika ipb", now_ms()],
        )
        .unwrap();

        let items = suggest(&conn, &Model::default(), "bioin", &[], 8);
        assert!(items
            .iter()
            .any(|item| item.kind == "search" && item.url == "bioinformatika ipb"));
    }

    #[test]
    fn suggest_hides_same_visible_site() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        let now = now_ms();
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
            params!["https://claude.ai/new", "New chat - Claude", now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
            params![
                "https://claude.ai/chat/abc",
                "New chat - Claude",
                now - 1000
            ],
        )
        .unwrap();

        let items = suggest(&conn, &Model::default(), "claude", &[], 8);
        let count = items
            .iter()
            .filter(|s| s.kind == "site" && s.url == "https://claude.ai/")
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn suggest_recommends_distinct_top_sites() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        let now = now_ms();
        for i in 0..8 {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![format!("https://youtube.com/watch?v={i}"), "YouTube", now - i],
            )
            .unwrap();
        }
        for host in [
            "chatgpt.com",
            "github.com",
            "reddit.com",
            "news.ycombinator.com",
        ] {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![format!("https://{host}/some/page"), host, now],
            )
            .unwrap();
        }

        let items = suggest(&conn, &Model::default(), "", &[], 8);
        let sites: Vec<&str> = items.iter().map(|s| s.url.as_str()).collect();
        assert!(sites.contains(&"https://youtube.com/"));
        assert!(sites.contains(&"https://chatgpt.com/"));
        assert!(sites.contains(&"https://github.com/"));
        assert!(sites.contains(&"https://reddit.com/"));
        assert!(sites.contains(&"https://news.ycombinator.com/"));
    }

    #[test]
    fn suggest_prefers_used_site_over_recent_login() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        let now = now_ms();
        for i in 0..12 {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![
                    format!("https://chatgpt.com/c/{i}"),
                    "ChatGPT",
                    now - 14 * 86_400_000 - i
                ],
            )
            .unwrap();
        }
        for i in 0..4 {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![
                    format!("https://login.microsoft.com/common/oauth2/{i}"),
                    "Sign in",
                    now - i
                ],
            )
            .unwrap();
        }

        let items = suggest(&conn, &Model::default(), "", &[], 8);
        assert_eq!(
            items.first().map(|s| s.url.as_str()),
            Some("https://chatgpt.com/")
        );
    }

    #[test]
    fn suggest_learns_empty_recommendation_pick() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );
            CREATE TABLE omnibox_learn (
                prefix TEXT NOT NULL,
                url TEXT NOT NULL,
                picks INTEGER NOT NULL DEFAULT 0,
                last_pick INTEGER NOT NULL,
                PRIMARY KEY (prefix, url)
            );",
        )
        .unwrap();
        let now = now_ms();
        for url in ["https://chatgpt.com/", "https://github.com/"] {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![url, url, now],
            )
            .unwrap();
        }
        let mut model = Model::default();
        learn(
            &conn,
            &mut model,
            "",
            "https://chatgpt.com/",
            &[
                "https://github.com/".to_string(),
                "https://chatgpt.com/".to_string(),
            ],
        );

        let items = suggest(&conn, &model, "", &[], 8);
        assert_eq!(
            items.first().map(|s| s.url.as_str()),
            Some("https://chatgpt.com/")
        );
    }

    #[test]
    fn suggest_uses_matching_trends() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        let trends = vec![Trend {
            title: "AI news".to_string(),
            traffic: 2000,
            traffic_label: "2,000+".to_string(),
            source: "Example News".to_string(),
            context: "Why AI is moving fast".to_string(),
            published: now_ms(),
        }];
        let items = suggest(&conn, &Model::default(), "ai", &trends, 8);
        assert!(items
            .iter()
            .any(|s| s.kind == "trend" && s.title == "AI news"));
        assert!(items
            .iter()
            .any(|s| s.kind == "trend" && s.sub.contains("Why AI is moving fast")));
    }

    #[test]
    fn suggest_limits_trends() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        let trends: Vec<Trend> = (0..6)
            .map(|i| Trend {
                title: format!("Trend {i}"),
                traffic: 1000,
                traffic_label: "1,000+".to_string(),
                source: String::new(),
                context: String::new(),
                published: now_ms(),
            })
            .collect();
        let items = suggest(&conn, &Model::default(), "trend", &trends, 8);
        let count = items.iter().filter(|s| s.kind == "trend").count();
        assert_eq!(count, TREND_LIMIT);
    }

    #[test]
    fn suggest_matches_trend_context() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        let trends = vec![Trend {
            title: "AI news".to_string(),
            traffic: 2000,
            traffic_label: "2,000+".to_string(),
            source: "Example News".to_string(),
            context: "Why AI is moving fast".to_string(),
            published: now_ms(),
        }];
        let items = suggest(&conn, &Model::default(), "moving fast", &trends, 8);
        assert!(items
            .iter()
            .any(|s| s.kind == "trend" && s.title == "AI news"));
    }

    fn prefs_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );
            CREATE TABLE omnibox_prefs (
                site TEXT PRIMARY KEY,
                pinned INTEGER NOT NULL DEFAULT 0,
                blocked INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE favicons (
                domain TEXT PRIMARY KEY,
                favicon_url TEXT NOT NULL,
                data_uri TEXT,
                updated_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn recommend_excludes_junk_and_ranks_by_visits() {
        let conn = prefs_conn();
        let now = now_ms();
        for i in 0..20 {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![format!("https://youtube.com/watch?v={i}"), "YouTube", now - i],
            )
            .unwrap();
        }
        // An auth host visited even more often must NOT be recommended.
        for i in 0..40 {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![
                    format!("https://login.microsoftonline.com/x/{i}"),
                    "Sign in",
                    now - i
                ],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
            params!["https://github.com/x", "GitHub", now],
        )
        .unwrap();

        let items = suggest(&conn, &Model::default(), "", &[], 8);
        assert!(!items
            .iter()
            .any(|s| s.url.contains("login.microsoftonline.com")));
        assert_eq!(
            items.first().map(|s| s.url.as_str()),
            Some("https://youtube.com/")
        );
    }

    #[test]
    fn recommend_pin_floats_to_top_and_block_hides() {
        let conn = prefs_conn();
        let now = now_ms();
        for i in 0..20 {
            conn.execute(
                "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
                params![format!("https://youtube.com/watch?v={i}"), "YouTube", now - i],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
            params!["https://github.com/x", "GitHub", now],
        )
        .unwrap();

        // Pin the lesser-visited site -> it must lead and be flagged pinned.
        set_pref(&conn, "https://github.com/", Some(true), None);
        let items = suggest(&conn, &Model::default(), "", &[], 8);
        assert_eq!(
            items.first().map(|s| s.url.as_str()),
            Some("https://github.com/")
        );
        assert!(items.first().map(|s| s.pinned).unwrap_or(false));

        // Block the most-visited site -> it disappears from recommendations.
        set_pref(&conn, "https://youtube.com/", None, Some(true));
        let items = suggest(&conn, &Model::default(), "", &[], 8);
        assert!(!items.iter().any(|s| s.url == "https://youtube.com/"));
    }

    #[test]
    fn recommendations_include_saved_favicon() {
        let conn = prefs_conn();
        let now = now_ms();
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, ?2, NULL, ?3)",
            params!["https://www.youtube.com/watch?v=abc", "YouTube", now],
        )
        .unwrap();
        repositories::set_favicon(
            &conn,
            "www.youtube.com",
            "https://www.youtube.com/s/desktop/favicon.ico",
        )
        .unwrap();
        repositories::set_favicon_data(
            &conn,
            "www.youtube.com",
            "https://www.youtube.com/s/desktop/favicon.ico",
            "data:image/png;base64,abc",
        )
        .unwrap();

        let items = suggest(&conn, &Model::default(), "", &[], 8);
        assert_eq!(
            items.first().map(|s| s.url.as_str()),
            Some("https://youtube.com/")
        );
        assert_eq!(
            items.first().and_then(|s| s.favicon.as_deref()),
            Some("data:image/png;base64,abc")
        );
    }

    #[test]
    fn prune_learned_urls_keeps_site_until_last_history_entry_is_removed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                workspace_id TEXT,
                visited_at INTEGER NOT NULL
            );
            CREATE TABLE omnibox_learn (
                prefix TEXT NOT NULL,
                url TEXT NOT NULL,
                picks INTEGER NOT NULL DEFAULT 0,
                last_pick INTEGER NOT NULL,
                PRIMARY KEY (prefix, url)
            );",
        )
        .unwrap();
        let now = now_ms();
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, 'One', NULL, ?2)",
            params!["https://example.test/one", now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1, 'Two', NULL, ?2)",
            params!["https://example.test/two", now],
        )
        .unwrap();
        record_pick(&conn, "ex", "https://example.test/", now);
        record_pick(&conn, "ex", "https://example.test/one", now);

        // Delete /one while /two still exists: /one learned pick is pruned, site root stays.
        conn.execute(
            "DELETE FROM history WHERE url = 'https://example.test/one'",
            [],
        )
        .unwrap();
        prune_learned_urls(&conn, &["https://example.test/one".to_string()]);
        let after_first: Vec<String> = load_assoc(&conn).into_iter().map(|a| a.url).collect();
        assert_eq!(after_first, vec!["https://example.test/"]);

        // Delete /two (last history entry for site): site root learned pick is now pruned too.
        conn.execute(
            "DELETE FROM history WHERE url = 'https://example.test/two'",
            [],
        )
        .unwrap();
        prune_learned_urls(&conn, &["https://example.test/two".to_string()]);
        assert!(load_assoc(&conn).is_empty());
    }
}
