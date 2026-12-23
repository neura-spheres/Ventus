fn save_session(state: &AppState) {
    let active_id = state.tab_manager.active_tab_id.as_deref();
    let result = repositories::save_session(
        &state.conn,
        &state.tab_manager.workspaces,
        &state.tab_manager.active_workspace_id,
        &state.tab_manager.tabs,
        active_id,
    );
    match result {
        Ok(()) => tracing::debug!(
            target: "ventus::session",
            tab_count = state.tab_manager.tabs.len(),
            active_tab = ?active_id,
            "[SESSION] saved session snapshot"
        ),
        Err(e) => tracing::warn!(
            target: "ventus::session",
            error = %e,
            "[SESSION] save_session FAILED — last session may not restore correctly"
        ),
    }
}

fn queue_session_save(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    next_id: &mut u64,
    pending: &mut Option<u64>,
) {
    if pending.is_some() {
        return;
    }
    *next_id = next_id.wrapping_add(1);
    let next = *next_id;
    *pending = Some(next);
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(SESSION_SAVE_DELAY).await;
        let _ = proxy.send_event(AppEvent::SaveSession { id: next });
    });
}

fn cloud_sync_kinds(event: &AppEvent) -> Option<(bool, bool, bool)> {
    match event {
        AppEvent::SyncPulled { .. } => Some((true, true, true)),
        AppEvent::ContentMetadata { .. } => Some((false, true, false)),
        AppEvent::Chrome(cmd) => match cmd {
            ChromeCommand::BookmarkAdd
            | ChromeCommand::BookmarkAddUrl { .. }
            | ChromeCommand::MoveBookmark { .. }
            | ChromeCommand::MoveBookmarkFolder { .. }
            | ChromeCommand::BookmarkRemove { .. }
            | ChromeCommand::BookmarkRemoveById { .. }
            | ChromeCommand::BookmarkRename { .. }
            | ChromeCommand::BookmarkSetIconOnly { .. }
            | ChromeCommand::BookmarkNewFolder
            | ChromeCommand::BookmarkCreateFolder { .. }
            | ChromeCommand::BookmarkMoveToFolder { .. }
            | ChromeCommand::BookmarkRemoveFromFolder { .. }
            | ChromeCommand::BookmarkFolderRename { .. }
            | ChromeCommand::BookmarkFolderDelete { .. } => Some((true, false, false)),
            ChromeCommand::HistoryClear
            | ChromeCommand::DeleteHistoryEntry { .. }
            | ChromeCommand::DeleteHistoryDay { .. } => Some((false, true, false)),
            ChromeCommand::SaveSettings { .. } => Some((false, false, true)),
            _ => None,
        },
        _ => None,
    }
}

fn queue_cloud_sync(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    id: &mut u64,
) {
    *id = id.wrapping_add(1).max(1);
    let next = *id;
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        let _ = proxy.send_event(AppEvent::SyncPush { id: next });
    });
}

/// Uploads everything marked dirty (bookmarks, history, settings) and clears the marks. Waits for
/// the upload before it, so an older copy never lands on top of a newer one.
fn push_cloud_sync(
    rt: &tokio::runtime::Runtime,
    state: &AppState,
    dirty: &mut (bool, bool, bool),
    upload: &mut Option<tokio::task::JoinHandle<()>>,
) {
    let (db, dh, ds) = std::mem::take(dirty);
    if !(db || dh || ds) {
        return;
    }
    let Some(session) = state.auth.clone() else {
        return;
    };
    let bookmarks = db.then(|| cloud_bookmarks_blob(state));
    let history = dh.then(|| cloud_history_blob(state));
    let settings = ds.then(|| serde_json::to_string(&state.settings).unwrap_or_default());
    let previous = upload.take();
    *upload = Some(rt.spawn(async move {
        if let Some(previous) = previous {
            let _ = tokio::time::timeout(Duration::from_secs(30), previous).await;
        }
        cloud::push_blobs(session, bookmarks, history, settings).await;
    }));
}

/// Lets the upload started on close finish, or the next launch would pull back what the user
/// just deleted. Capped: Ventus can't be opened again until this process is gone.
fn finish_cloud_sync(rt: &tokio::runtime::Runtime, push: Option<tokio::task::JoinHandle<()>>) {
    if let Some(push) = push {
        let done = rt.block_on(async {
            tokio::time::timeout(CLOSE_SYNC_TIMEOUT, push).await.is_ok()
        });
        if !done {
            tracing::warn!(target: "ventus::sync", "closed before the last sync finished");
        }
    }
}

fn cloud_bookmarks_blob(state: &AppState) -> String {
    let bookmarks = repositories::list_bookmarks(&state.conn).unwrap_or_default();
    let folders = repositories::list_bookmark_folders(&state.conn).unwrap_or_default();
    serde_json::json!({ "bookmarks": bookmarks, "folders": folders }).to_string()
}

fn cloud_history_blob(state: &AppState) -> String {
    let history = repositories::list_history(&state.conn, 150).unwrap_or_default();
    serde_json::to_string(&history).unwrap_or_else(|_| "[]".to_string())
}

fn should_save_session(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::ContentNav { .. }
            | AppEvent::ContentMetadata { .. }
            | AppEvent::Chrome(ChromeCommand::Navigate { .. })
            | AppEvent::Chrome(ChromeCommand::NavigateFromOverlay { .. })
            | AppEvent::Chrome(ChromeCommand::Back)
            | AppEvent::Chrome(ChromeCommand::Forward)
            | AppEvent::Chrome(ChromeCommand::NewTab)
            | AppEvent::Chrome(ChromeCommand::CloseTab { .. })
            | AppEvent::Chrome(ChromeCommand::SwitchTab { .. })
            | AppEvent::Chrome(ChromeCommand::PinTab { .. })
            | AppEvent::Chrome(ChromeCommand::UnpinTab { .. })
            | AppEvent::Chrome(ChromeCommand::MoveTab { .. })
            | AppEvent::Chrome(ChromeCommand::NewWorkspace { .. })
            | AppEvent::Chrome(ChromeCommand::RenameWorkspace { .. })
            | AppEvent::Chrome(ChromeCommand::DeleteWorkspace { .. })
            | AppEvent::Chrome(ChromeCommand::SwitchWorkspace { .. })
            | AppEvent::Chrome(ChromeCommand::ReopenTab)
            | AppEvent::Chrome(ChromeCommand::OpenInNewTab { .. })
    )
}

fn notification_view<'a>(
    id: &str,
    tabs: &'a HashMap<String, WebView>,
    app_panels: &'a HashMap<String, WebView>,
) -> Option<&'a WebView> {
    tabs.get(id)
        .or_else(|| app_panels.get(id.strip_prefix("__app__:")?))
}

fn allowed_notification_origin(
    source: &str,
    view: Option<&WebView>,
    settings: &config::AppSettings,
) -> Option<String> {
    let origin = notification_origin(source)?;
    let current = notification_origin(&view?.url().ok()?)?;
    (current == origin && tab_notifications_allowed(&origin, settings)).then_some(origin)
}

const NOTIFICATION_BURST_LIMIT: usize = 8;
const NOTIFICATION_BURST_WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
struct NotificationRateLimiter {
    buckets: HashMap<String, Vec<Instant>>,
}

impl NotificationRateLimiter {
    fn allow(&mut self, origin: &str, now: Instant) -> bool {
        self.buckets.retain(|_, times| {
            times.retain(|t| now.saturating_duration_since(*t) <= NOTIFICATION_BURST_WINDOW);
            !times.is_empty()
        });
        let times = self.buckets.entry(origin.to_string()).or_default();
        if times.len() >= NOTIFICATION_BURST_LIMIT {
            return false;
        }
        times.push(now);
        true
    }
}

fn notification_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

fn notification_site_label(raw: &str) -> String {
    let Ok(url) = url::Url::parse(raw) else {
        return String::new();
    };
    let Some(host) = url.host_str() else {
        return String::new();
    };
    site_case(&site_stem(host))
}

fn site_stem(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').filter(|p| !p.is_empty()).collect();
    if labels.is_empty() {
        return String::new();
    }
    if labels.len() == 1 {
        return labels[0].to_string();
    }
    let mut idx = labels.len().saturating_sub(2);
    let slds = ["ac", "co", "com", "edu", "gov", "net", "org"];
    if labels.last().map(|p| p.len() == 2).unwrap_or(false)
        && slds.contains(&labels[idx])
        && idx > 0
    {
        idx -= 1;
    }
    labels[idx].to_string()
}

fn site_case(stem: &str) -> String {
    let lower = stem.to_ascii_lowercase();
    match lower.as_str() {
        "whatsapp" => "WhatsApp".to_string(),
        "youtube" => "YouTube".to_string(),
        "chatgpt" => "ChatGPT".to_string(),
        "github" => "GitHub".to_string(),
        "gmail" => "Gmail".to_string(),
        "google" => "Google".to_string(),
        "linkedin" => "LinkedIn".to_string(),
        _ => lower
            .split(['-', '_'])
            .filter(|p| !p.is_empty())
            .map(title_word)
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn title_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    first.to_uppercase().chain(chars).collect()
}

fn notification_icons(icon: &str, origin: &str, favicon: Option<&str>) -> Vec<String> {
    let mut icons = Vec::new();
    push_icon(&mut icons, notification_icon_url(icon, origin));
    push_icon(
        &mut icons,
        favicon.and_then(|v| notification_icon_url(v, origin)),
    );
    push_icon(&mut icons, origin_favicon(origin));
    push_icon(&mut icons, google_favicon(origin));
    icons
}

fn push_icon(icons: &mut Vec<String>, icon: Option<String>) {
    let Some(icon) = icon else {
        return;
    };
    if icons.iter().any(|i| i == &icon) {
        return;
    }
    icons.push(icon);
}

fn notification_icon_url(raw: &str, base: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("data:") || raw.starts_with("blob:") {
        return None;
    }
    let url = url::Url::parse(raw)
        .or_else(|_| url::Url::parse(base).and_then(|base| base.join(raw)))
        .ok()?;
    // No file://: Windows would open `file://host/share` itself and send the user's NTLM hash.
    // Like Chromium, only web icons, which Ventus downloads and hands to the toast as its own file.
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(url.to_string())
}

fn origin_favicon(origin: &str) -> Option<String> {
    let mut url = url::Url::parse(origin).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_path("/favicon.ico");
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn google_favicon(origin: &str) -> Option<String> {
    let url = url::Url::parse(origin).ok()?;
    let host = url.host_str()?;
    Some(format!(
        "https://www.google.com/s2/favicons?domain={}&sz=64",
        host
    ))
}

async fn cache_notification_icon(icons: Vec<String>) -> String {
    for icon in icons {
        if let Some(path) = cache_notification_icon_url(&icon).await {
            return path;
        }
    }
    String::new()
}

/// Shared pooled HTTP client for Ventus background requests (feed, rates, Wikipedia, DDG, icons).
/// Keeps `cookie_store(false)` (default) so cookies never leak across unrelated origins.
fn shared_http_client() -> Option<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .user_agent(crate::version::USER_AGENT)
                .timeout(Duration::from_secs(10))
                .pool_idle_timeout(Duration::from_secs(60))
                .build()
                .ok()
        })
        .as_ref()
}

async fn cache_notification_icon_url(icon: &str) -> Option<String> {
    let url = url::Url::parse(icon).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let path = notification_icon_path(icon);
    if path.is_file() {
        return notification_icon_file_url(&path);
    }
    let bytes = download_notification_icon(icon).await?;
    tokio::task::spawn_blocking(move || write_notification_icon(&path, &bytes))
        .await
        .ok()
        .flatten()
}

async fn download_notification_icon(icon: &str) -> Option<Vec<u8>> {
    let client = shared_http_client()?;
    let resp = client
        .get(icon)
        .timeout(Duration::from_secs(3))
        .header(reqwest::header::USER_AGENT, browser_user_agent())
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 1_500_000 {
        return None;
    }
    Some(bytes.to_vec())
}

fn write_notification_icon(path: &std::path::Path, bytes: &[u8]) -> Option<String> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = img.resize(64, 64, image::imageops::FilterType::Lanczos3);
    let dir = path.parent()?;
    std::fs::create_dir_all(dir).ok()?;
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .ok()?;
    std::fs::write(path, buf).ok()?;
    notification_icon_file_url(path)
}

fn notification_icon_path(icon: &str) -> std::path::PathBuf {
    utils::platform::data_dir()
        .join("notification-icons")
        .join(format!("{}.png", notification_icon_hash(icon)))
}

fn notification_icon_file_url(path: &std::path::Path) -> Option<String> {
    url::Url::from_file_path(path)
        .ok()
        .map(|url| url.to_string())
}

fn notification_icon_hash(icon: &str) -> u64 {
    let mut h = DefaultHasher::new();
    icon.hash(&mut h);
    h.finish()
}

fn repeated_native_load_start(state: &AppState, event: &AppEvent) -> bool {
    let AppEvent::ContentLoadStart {
        tab_id,
        url,
        native,
        ..
    } = event
    else {
        return false;
    };
    if !*native {
        return false;
    }
    let clean_url = crate::utils::url::clean_tracking_url(url);
    if clean_url.trim().is_empty()
        || clean_url == "about:blank"
        || clean_url.starts_with("neura://")
    {
        return false;
    }
    let Some(tab) = state.tab_manager.get_tab(tab_id) else {
        return false;
    };
    if tab.status != crate::browser::tab::TabStatus::Loading {
        return false;
    }
    let current_match = app::same_nav(&tab.url, &clean_url);
    let pending_match = state
        .pending_nav_urls
        .get(tab_id)
        .map(|expected| app::same_nav(expected, &clean_url))
        .unwrap_or(false);
    let native_match = state
        .native_loads
        .get(tab_id)
        .map(|expected| app::same_nav(expected, &clean_url))
        .unwrap_or(false);
    current_match || pending_match || native_match
}

fn stale_canceled_nav_failure(state: &AppState, event: &AppEvent) -> bool {
    let AppEvent::ContentNavigationFailed {
        tab_id,
        status,
        error_page,
        nav_id,
        ..
    } = event
    else {
        return false;
    };
    if *error_page || !canceled_web_error_status(*status) {
        return false;
    }
    state.is_stale_nav_id(tab_id, *nav_id)
}

fn save_window_size(window: &tao::window::Window, state: &mut AppState, maxed: bool) {
    if state.content_fullscreen || maxed {
        return;
    }
    let size = window.inner_size();
    let scale = window.scale_factor().max(1.0);
    state.settings.window_width = (size.width as f64 / scale).round() as u32;
    state.settings.window_height = (size.height as f64 / scale).round() as u32;
    state.save_settings();
}

#[cfg(test)]
mod cloud_sync_tests {
    use super::*;

    fn kinds(cmd: serde_json::Value) -> Option<(bool, bool, bool)> {
        cloud_sync_kinds(&AppEvent::Chrome(serde_json::from_value(cmd).unwrap()))
    }

    #[test]
    fn every_bookmark_and_history_edit_is_synced() {
        for cmd in [
            serde_json::json!({"cmd": "bookmark_add"}),
            serde_json::json!({"cmd": "bookmark_add_url", "url": "https://a.test"}),
            serde_json::json!({"cmd": "move_bookmark", "id": "a"}),
            serde_json::json!({"cmd": "move_bookmark_folder", "id": "a"}),
            serde_json::json!({"cmd": "bookmark_remove", "url": "https://a.test"}),
            serde_json::json!({"cmd": "bookmark_remove_by_id", "id": "a"}),
            serde_json::json!({"cmd": "bookmark_rename", "id": "a", "title": "A"}),
            serde_json::json!({"cmd": "bookmark_set_icon_only", "id": "a", "icon_only": true}),
            serde_json::json!({"cmd": "bookmark_create_folder", "bookmark_id_a": "a", "bookmark_id_b": "b"}),
            serde_json::json!({"cmd": "bookmark_move_to_folder", "bookmark_id": "a", "folder_id": "f"}),
            serde_json::json!({"cmd": "bookmark_remove_from_folder", "bookmark_id": "a"}),
            serde_json::json!({"cmd": "bookmark_folder_rename", "folder_id": "f", "name": "F"}),
            serde_json::json!({"cmd": "bookmark_folder_delete", "folder_id": "f"}),
            serde_json::json!({"cmd": "bookmark_new_folder"}),
        ] {
            assert_eq!(kinds(cmd.clone()), Some((true, false, false)), "{cmd}");
        }
        for cmd in [
            serde_json::json!({"cmd": "history_clear"}),
            serde_json::json!({"cmd": "delete_history_entry", "id": 1}),
            serde_json::json!({"cmd": "delete_history_day", "start": 0, "end": 1}),
        ] {
            assert_eq!(kinds(cmd.clone()), Some((false, true, false)), "{cmd}");
        }
        assert_eq!(kinds(serde_json::json!({"cmd": "reload"})), None);
    }

    #[test]
    fn closing_waits_for_the_upload_but_not_forever() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        // The event loop thread runs inside this same guard.
        let _guard = rt.enter();
        let sent = Arc::new(AtomicBool::new(false));
        let done = sent.clone();
        finish_cloud_sync(
            &rt,
            Some(rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                done.store(true, Ordering::SeqCst);
            })),
        );
        assert!(sent.load(Ordering::SeqCst));

        let start = Instant::now();
        finish_cloud_sync(&rt, Some(rt.spawn(std::future::pending())));
        assert!(start.elapsed() < CLOSE_SYNC_TIMEOUT * 2);
        finish_cloud_sync(&rt, None);
    }
}

#[cfg(test)]
mod notification_icon_tests {
    #[test]
    fn page_icons_never_point_windows_at_files() {
        let origin = "https://example.com/app/";
        let icons = super::notification_icons(
            "file://attacker/share/x.png",
            origin,
            Some("file:///C:/Windows/x.ico"),
        );
        assert!(icons.iter().all(|i| i.starts_with("https://")), "{icons:?}");
        assert_eq!(
            super::notification_icon_url("img/bell.png", origin).as_deref(),
            Some("https://example.com/app/img/bell.png")
        );
        assert_eq!(super::notification_icon_url("\\\\attacker\\share\\x.png", "file:///C:/page.html"), None);
    }

    #[test]
    fn notification_rate_limiter_caps_bursts_and_recovers_after_window() {
        let mut limiter = super::NotificationRateLimiter::default();
        let start = std::time::Instant::now();
        for _ in 0..super::NOTIFICATION_BURST_LIMIT {
            assert!(limiter.allow("https://web.whatsapp.com", start));
        }
        assert!(!limiter.allow("https://web.whatsapp.com", start));
        // Other origins remain unaffected.
        assert!(limiter.allow("https://mail.google.com", start));
        // Recovers once the sliding window elapses.
        let later = start + super::NOTIFICATION_BURST_WINDOW + std::time::Duration::from_millis(1);
        assert!(limiter.allow("https://web.whatsapp.com", later));
    }
}
