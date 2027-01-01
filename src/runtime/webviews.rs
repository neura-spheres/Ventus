#[derive(Debug, PartialEq, Eq)]
struct ResourceFailureInfo {
    resource_type: &'static str,
    host: String,
    same_host: bool,
    status: u16,
    duration_ms: u64,
    protocol: String,
    source: &'static str,
}

fn sanitize_resource_failure(
    value: &serde_json::Value,
    incognito: bool,
) -> Option<ResourceFailureInfo> {
    let resource_type = match value.get("resource_type").and_then(|v| v.as_str())? {
        "stylesheet" => "stylesheet",
        "script" => "script",
        _ => return None,
    };
    let raw_host = value
        .get("host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let host = if incognito {
        "<incognito>".to_string()
    } else {
        if raw_host.starts_with('/') || raw_host.starts_with('\\') {
            return None;
        }
        let parsed = if raw_host.contains("://") {
            url::Url::parse(raw_host).ok()
        } else {
            url::Url::parse(&format!("http://{raw_host}")).ok()
        };
        parsed
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .and_then(|u| u.host_str().map(|h| h.chars().take(128).collect()))
            .filter(|h: &String| !h.is_empty())?
    };
    let same_host = value
        .get("same_host")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let status = value
        .get("status")
        .and_then(|v| v.as_u64())
        .map(|s| s.min(999) as u16)
        .unwrap_or(0);
    let duration_ms = value
        .get("duration_ms")
        .and_then(|v| v.as_u64())
        .map(|d| d.min(600_000))
        .unwrap_or(0);
    let protocol: String = value
        .get("protocol")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '-' | '_'))
        .take(16)
        .collect();
    let source = match value.get("source").and_then(|v| v.as_str()) {
        Some("dom_error") => "dom_error",
        Some("perf") => "perf",
        _ => "unknown",
    };
    Some(ResourceFailureInfo {
        resource_type,
        host,
        same_host,
        status,
        duration_ms,
        protocol,
        source,
    })
}

fn is_internal_error_url(url: &str) -> bool {
    let u = url.trim_start();
    u.starts_with("chrome-error:") || u.starts_with("chrome://") || u.starts_with("edge://")
}

fn apply_tab_mute(
    state: &mut AppState,
    views: &HashMap<String, WebView>,
    tab_id: &str,
    muted: bool,
) -> anyhow::Result<()> {
    if let Some(tab) = state.tab_manager.get_tab_mut(tab_id) {
        if let Some(view) = views.get(tab_id) {
            set_webview_muted(view, muted)?;
        }
        tab.is_muted = muted;
    }
    Ok(())
}

fn set_webview_muted(view: &WebView, muted: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
        use wv2core::Interface;
        unsafe {
            let core = view
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_8>()?;
            core.SetIsMuted(wv2win::Win32::Foundation::BOOL::from(muted))?;
        }
    }
    #[cfg(not(windows))]
    let _ = (view, muted);
    Ok(())
}

/// Create a content WebView, retrying briefly when WebView2 reports the user-data profile
/// is locked / in use (HRESULT 0x800700AA, ERROR_BUSY).

fn build_content_webview(
    window: &tao::window::Window,
    tab_id: &str,
    url: &str,
    rect: Rect,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    web_context: &mut wry::WebContext,
    incognito: bool,
    download_dir: std::sync::Arc<std::sync::Mutex<DownloadPrefs>>,
    state: &AppState,
    browser_args: &str,
    load_now: bool,
) -> anyhow::Result<WebView> {
    anyhow::ensure!(!state.tab_manager.get_tab(tab_id).is_some_and(|t| t.legacy.is_some()), "Tab uses Legacy Mode");
    const MAX_ATTEMPTS: u32 = 6;
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let result = build_content_webview_once(
            window,
            tab_id,
            url,
            rect,
            proxy.clone(),
            web_context,
            incognito,
            std::sync::Arc::clone(&download_dir),
            state,
            browser_args,
            load_now,
        );
        match result {
            Ok(wv) => {
                // Tab views are built before their first navigation, including on wake/rebuild.
                if state
                    .tab_manager
                    .get_tab(tab_id)
                    .is_some_and(|tab| tab.is_muted)
                {
                    set_webview_muted(&wv, true)?;
                }
                if attempt > 1 {
                    tracing::info!(target: "ventus::nav", tab = %tab_id, attempt, "content WebView created after retrying a busy profile lock");
                }
                return Ok(wv);
            }
            Err(e) if attempt < MAX_ATTEMPTS && is_profile_busy_error(&e) => {
                tracing::warn!(target: "ventus::nav", tab = %tab_id, attempt, error = %e, "content WebView profile busy (locked); retrying");
                std::thread::sleep(Duration::from_millis(600));
            }
            Err(e) => return Err(e),
        }
    }
}

/// True when a WebView2 build error is the transient "user-data profile is locked / in use"
/// failure (ERROR_BUSY, 0x800700AA) that a short retry can clear.
fn is_profile_busy_error(err: &anyhow::Error) -> bool {
    is_busy_message(&err.to_string())
}

fn is_busy_message(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("0x800700aa") || m.contains("requested resource is in use")
}

/// What a content page may send through window.ipc without its own handler.
/// Pages can fake any message, so shortcuts and entering fullscreen stay off this list: Rust
/// gets those natively (attach_accelerators, attach_fullscreen_handler).
fn content_command_allowed(cmd: &ChromeCommand) -> bool {
    matches!(
        cmd,
        ChromeCommand::SidebarAutoClose                  // mousemove auto-hide signal
            | ChromeCommand::ContentFullscreenChange { active: false } // Escape
            | ChromeCommand::ZoomDelta { .. } // Ctrl+wheel, Ctrl +/-
            | ChromeCommand::ZoomReset { .. }             // Ctrl+0
    )
}

static SIDEBAR_AUTO_HIDE_PEEKING: AtomicBool = AtomicBool::new(false);

fn build_content_webview_once(
    window: &tao::window::Window,
    tab_id: &str,
    url: &str,
    rect: Rect,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    web_context: &mut wry::WebContext,
    incognito: bool,
    download_dir: std::sync::Arc<std::sync::Mutex<DownloadPrefs>>,
    state: &AppState,
    browser_args: &str,
    load_now: bool,
) -> anyhow::Result<WebView> {
    if incognito {
        crate::utils::log_buffer::mark_private_tab(tab_id);
    }
    let global_zoom = tab_zoom(state, tab_id);
    let theme = webview_theme(&state.settings.appearance.theme);
    let privacy = &state.settings.privacy;
    let is_neura = url.starts_with("neura://");
    let proxy_ipc = proxy.clone();
    #[cfg(not(windows))]
    let proxy_load = proxy.clone();
    let tab_id_ipc = tab_id.to_string();
    let media_key = uuid::Uuid::new_v4().to_string();
    let media_key_ipc = uuid::Uuid::new_v4().to_string();
    let pwd_key = uuid::Uuid::new_v4().to_string();
    let pwd_key_ipc = pwd_key.clone();
    let pip_key = uuid::Uuid::new_v4().to_string();
    let pip_key_ipc = pip_key.clone();
    #[cfg(not(windows))]
    let tab_id_str = tab_id.to_string();
    let _ = &download_dir;

    let link_key = uuid::Uuid::new_v4().to_string();
    let link_hint = std::rc::Rc::new(std::cell::Cell::new(None));
    let link_hint_ipc = link_hint.clone();
    let is_tab = state.tab_manager.get_tab(tab_id).is_some();
    let background = is_tab && state.tab_manager.active_tab_id.as_deref() != Some(tab_id);
    let builder = WebViewBuilder::new_as_child(window)
        .with_focused(!background)
        .with_visible(!background)
        .with_bounds(rect)
        .with_background_color(content_bg_for_theme(theme))
        .with_incognito(false)
        .with_initialization_script(&content_initialization_script(
            global_zoom,
            state.ad_block_engine.init_script(),
            privacy.fingerprint_protection,
            state.fingerprint_seed(incognito),
            &pwd_key,
            &pip_key,
        ));
    let builder = if is_tab {
        builder.with_initialization_script(&LINK_CLICK_SCRIPT.replace("__LINK_KEY__", &link_key))
    } else {
        builder
    };
    #[cfg(windows)]
    let builder = if !tab_id.starts_with("__app__:") {
        builder.with_initialization_script(&media_frame_script(&media_key, &media_key_ipc))
    } else {
        builder
    };
    #[cfg(windows)]
    let builder = builder
        .with_browser_accelerator_keys(false)
        .with_theme(theme)
        .with_additional_browser_args(browser_args.to_string());
    #[cfg(not(windows))]
    let _ = theme;
    let builder = builder
        .with_ipc_handler(move |req: wry::http::Request<String>| {
            let body = req.body();
            // Fast-path high-frequency mousemove close signal: skip JSON parsing and event-loop
            // wakeups completely whenever the auto-hide sidebar is not currently peeking.
            if body == r#"{"cmd":"sidebar_auto_close"}"# {
                if SIDEBAR_AUTO_HIDE_PEEKING.load(Ordering::Relaxed) {
                    let _ = proxy_ipc
                        .send_event(AppEvent::Chrome(ChromeCommand::SidebarAutoClose));
                }
                return;
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
                if value["cmd"] == "media_hover" {
                    if !MEDIA_ENABLED.load(Ordering::Acquire) || !MEDIA_BUTTON.load(Ordering::Acquire)
                        || body.len() > 512
                        || value["key"].as_str() != Some(media_key_ipc.as_str())
                    {
                        return;
                    }
                    if let Ok(hover) = serde_json::from_value::<Option<ui::events::MediaHover>>(value["hover"].clone()) {
                        if hover.as_ref().is_some_and(|h| h.token == 0 || !(0.0..=1e6).contains(&h.top) ||
                            !(1.0..=1e6).contains(&h.right) || !(1.0..=1e6).contains(&h.width) ||
                            !(1.0..=1e6).contains(&h.height)) { return; }
                        let _ = proxy_ipc.send_event(AppEvent::MediaHover {
                            tab_id: tab_id_ipc.clone(),
                            hover,
                        });
                    }
                    return;
                }
                if value["cmd"] == "link_click_hint" {
                    if is_tab && value["key"].as_str() == Some(link_key.as_str()) {
                        if let (Some(url), Some(foreground)) = (value["url"].as_str(), value["foreground"].as_bool()) {
                            link_hint_ipc.set(Some(LinkClickHint {
                                url: url.to_owned(),
                                foreground,
                                at: std::time::Instant::now(),
                            }));
                        }
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("open_in_new_tab") {
                    let url = value
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    // shortcut: a page can still forge a drop and open http(s) tabs without a
                    // gesture; handle drops natively if that gets abused.
                    if crate::utils::url::is_droppable_link(&url) {
                        let _ = proxy_ipc
                            .send_event(AppEvent::Chrome(ChromeCommand::OpenInNewTab { url }));
                    }
                    return;
                }
                if value["cmd"] == "pip_video" {
                    if value["key"].as_str() == Some(pip_key_ipc.as_str()) {
                        set_pip_owner(&tab_id_ipc, None, value["active"] == true);
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("pip_request") {
                    if value.get("key").and_then(|v| v.as_str()) == Some(pip_key_ipc.as_str()) {
                        let source = ipc_source(&req);
                        let Some(origin) = normalize_webview_origin(&source) else { return; };
                        let dimension = |key: &str| value[key].as_u64().unwrap_or(0).min(10000) as u32;
                        let disallow = value
                            .get("disallow_return_to_opener")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let trigger = if value["auto_entered"] == true {
                            PipTrigger::TabSwitch
                        } else if value["from_share"] == true {
                            PipTrigger::Share
                        } else {
                            PipTrigger::Manual
                        };
                        PENDING_PIP_HINTS.with(|hints| hints.borrow_mut().record(
                            tab_id_ipc.clone(), dimension("width"), dimension("height"),
                            disallow, trigger, origin, std::time::Instant::now(),
                        ));
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("context_menu") {
                    let x = value.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let y = value.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let link_url = value
                        .get("link_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let image_src = value
                        .get("image_src")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let selected_text = value
                        .get("selected_text")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let page_url = value
                        .get("page_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let can_back = value
                        .get("can_back")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let editor = value
                        .get("editor")
                        .and_then(|value| serde::Deserialize::deserialize(value).ok());
                    let has_video = value
                        .get("has_video")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let video_in_pip = value
                        .get("video_in_pip")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let _ = proxy_ipc.send_event(AppEvent::ContentContextMenu {
                        tab_id: tab_id_ipc.clone(),
                        x,
                        y,
                        link_url,
                        image_src,
                        selected_text,
                        page_url,
                        can_back,
                        editor,
                        from_subframe: false,
                        has_video,
                        video_in_pip,
                        media: None,
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_nav_state") {
                    let can_back = value
                        .get("can_back")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let can_forward = value
                        .get("can_forward")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let _ = proxy_ipc.send_event(AppEvent::ContentNavState {
                        tab_id: tab_id_ipc.clone(),
                        can_back,
                        can_forward,
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_lost_files") {
                    let _ = proxy_ipc.send_event(AppEvent::ContentLostFiles {
                        tab_id: tab_id_ipc.clone(),
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_resource_failed") {
                    if let Some(info) = sanitize_resource_failure(&value, incognito) {
                        tracing::warn!(
                            target: "ventus::resource",
                            tab = %tab_id_ipc,
                            resource_type = info.resource_type,
                            host = %info.host,
                            same_host = info.same_host,
                            status = info.status,
                            duration_ms = info.duration_ms,
                            protocol = %info.protocol,
                            source = info.source,
                            "[RESOURCE_FAILED]"
                        );
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_first_paint") {
                    if value.get("url").and_then(|v| v.as_str()).is_some_and(is_recoverable_nav_url) {
                        let _ = proxy_ipc.send_event(AppEvent::ContentFirstPaint {
                            tab_id: tab_id_ipc.clone(),
                        });
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_progress") {
                    let progress = value
                        .get("progress")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0)
                        .clamp(0.0, 1.0);
                    let url = value
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    if is_internal_error_url(&url) {
                        return;
                    }
                    let _ = proxy_ipc.send_event(AppEvent::ContentLoadProgress {
                        tab_id: tab_id_ipc.clone(),
                        url,
                        progress,
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_metadata") {
                    let url = value
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    // The page writes this URL; pushState can only stay on the document's origin,
                    // so a different origin is a spoofed address bar.
                    if is_internal_error_url(&url)
                        || !crate::utils::url::same_origin(&url, &ipc_source(&req))
                    {
                        return;
                    }
                    let title = value
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let favicon = value
                        .get("favicon")
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                        .map(|v| v.to_string());
                    let replace = value
                        .get("replace")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let _ = proxy_ipc.send_event(AppEvent::ContentMetadata {
                        tab_id: tab_id_ipc.clone(),
                        url,
                        title,
                        favicon,
                        replace,
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("save_image_data") {
                    let id = value
                        .get("save_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let ok = value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    let data = value
                        .get("data")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let _ = proxy_ipc.send_event(AppEvent::SaveImageData { id, ok, data });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("copy_image_data") {
                    let ok = value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    let data = value
                        .get("data")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let src = value
                        .get("src")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let _ = proxy_ipc.send_event(AppEvent::CopyImageData {
                        tab_id: tab_id_ipc.clone(),
                        ok,
                        data,
                        src,
                    });
                    return;
                }
                // Password messages use the URL WebView2 reports and a per-tab token kept out of page scripts.
                let page_origin =
                    || crate::storage::passwords::page_origin(&req.uri().to_string());
                let pwd_authorized =
                    || value.get("key").and_then(|v| v.as_str()) == Some(pwd_key_ipc.as_str());
                if value.get("cmd").and_then(|v| v.as_str()) == Some("pwd_fill_request") {
                    if pwd_authorized() {
                        if let Some(origin) = page_origin() {
                            let _ = proxy_ipc.send_event(AppEvent::PwdFillRequest {
                                tab_id: tab_id_ipc.clone(),
                                origin,
                                field: ui::events::FieldRect::from_page(&value["field"]),
                            });
                        }
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("pwd_signup_form") {
                    if pwd_authorized() {
                        if let Some(origin) = page_origin() {
                            let _ = proxy_ipc.send_event(AppEvent::PwdSignupForm {
                                tab_id: tab_id_ipc.clone(),
                                origin,
                                field: ui::events::FieldRect::from_page(&value["field"]),
                            });
                        }
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("pwd_offer_hide") {
                    if pwd_authorized() {
                        let _ = proxy_ipc.send_event(AppEvent::PwdOfferHide {
                            tab_id: tab_id_ipc.clone(),
                        });
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("pwd_capture") {
                    if pwd_authorized() {
                        let origin = page_origin().unwrap_or_default();
                        let username = value
                            .get("username")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        let password = value
                            .get("password")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        if !origin.is_empty() {
                            let _ = proxy_ipc.send_event(AppEvent::PwdCapture {
                                tab_id: tab_id_ipc.clone(),
                                origin,
                                username,
                                password,
                            });
                        }
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("content_pointer_down") {
                    let _ =
                        proxy_ipc.send_event(AppEvent::Chrome(ChromeCommand::ContentPointerDown));
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("translate_unavailable") {
                    // The host WebView2 reports, not the one the page names.
                    let host = ipc_source_host(&req);
                    let silent = value
                        .get("silent")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if !host.is_empty() {
                        let _ = proxy_ipc.send_event(AppEvent::TranslateUnavailable {
                            host,
                            silent,
                            incognito,
                        });
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("translate_available") {
                    // The host WebView2 reports, not the one the page names.
                    let host = ipc_source_host(&req);
                    if !host.is_empty() && !incognito {
                        let _ = proxy_ipc.send_event(AppEvent::TranslateAvailable { host });
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("web_notification") {
                    let get = |k: &str| {
                        value
                            .get(k)
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string()
                    };
                    let id = get("id");
                    if !id.is_empty() {
                        let _ = proxy_ipc.send_event(AppEvent::WebNotification {
                            tab_id: tab_id_ipc.clone(),
                            id,
                            title: get("title"),
                            body: get("body"),
                            icon: get("icon"),
                            origin: ipc_source(&req),
                            silent: value.get("silent").and_then(|v| v.as_bool()).unwrap_or(false),
                        });
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("drag_edge_peek") {
                    let _ = proxy_ipc.send_event(AppEvent::ContentEdgePeek {
                        tab_id: tab_id_ipc.clone(),
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("chatgpt_response_ready") {
                    let _ = proxy_ipc.send_event(AppEvent::ChatGptResponseReady {
                        tab_id: tab_id_ipc.clone(),
                        origin: ipc_source(&req),
                    });
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("web_notification_close") {
                    let id = value
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    if !id.is_empty() {
                        let _ = proxy_ipc.send_event(AppEvent::WebNotificationClose {
                            tab_id: tab_id_ipc.clone(),
                            id,
                        });
                    }
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("tab_audio_state") {
                    let playing = value
                        .get("playing")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let active = value
                        .get("active")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(playing);
                    let _ = proxy_ipc.send_event(AppEvent::Chrome(ChromeCommand::TabAudioState {
                        tab_id: tab_id_ipc.clone(),
                        playing,
                        active,
                    }));
                    return;
                }
                if value.get("cmd").and_then(|v| v.as_str()) == Some("media_session_update") {
                    let get = |k: &str| {
                        value
                            .get(k)
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string()
                    };
                    if let Some(state) = crate::smtc::MediaPlaybackState::parse(&get("state")) {
                        let _ = proxy_ipc.send_event(AppEvent::MediaSessionUpdate(
                            crate::smtc::MediaSessionUpdate {
                                tab_id: tab_id_ipc.clone(),
                                state,
                                title: get("title"),
                                artist: get("artist"),
                                album: get("album"),
                                artwork: get("artwork"),
                                can_next: value
                                    .get("can_next")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false),
                                can_prev: value
                                    .get("can_prev")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false),
                            },
                        ));
                    }
                    return;
                }
            }
            // SECURITY: content WebViews host untrusted web pages, and every page has
            // window.ipc.postMessage. This fallthrough must NOT forward commands blindly —
            // doing so would let any site disable HTTPS-only (save_settings), execute a
            // local file (open_file), trigger an update install (install_update), close the
            // window (window_close), hijack navigation, etc.
            //
            // Only forward the small set of NON-privileged UI/state commands that the
            // injected content_initialization_script legitimately emits and that are not
            // already handled explicitly above. Everything else is dropped.
            //
            // When adding a new content→Rust command to the content init script, it MUST be
            // added to this whitelist too, otherwise it will be silently ignored here.
            if let Ok(mut cmd) = serde_json::from_str::<ChromeCommand>(body) {
                if content_command_allowed(&cmd) {
                    if let ChromeCommand::ZoomDelta { from_tab, .. }
                    | ChromeCommand::ZoomReset { from_tab } = &mut cmd
                    {
                        *from_tab = Some(tab_id_ipc.clone());
                    }
                    let _ = proxy_ipc.send_event(AppEvent::Chrome(cmd));
                } else {
                    tracing::debug!("blocked untrusted content IPC command");
                }
            }
        })
        .with_navigation_handler({
            let trust = state.trust.clone();
            let owner = tab_id.to_owned();
            let proxy_nav = proxy.clone();
            move |url| {
                if trust.lock().unwrap().intercept(&owner, &url) {
                    let _ = proxy_nav.send_event(AppEvent::UpgradeHttp { tab_id: owner.clone(), url });
                    return false;
                }
                if !url.trim().is_empty() && url != "about:blank" {
                    #[cfg(not(windows))]
                    {
                        let _ = proxy_nav.send_event(AppEvent::ContentLoadStart {
                            tab_id: owner.clone(),
                            url: url.clone(),
                            native: true,
                            nav_id: 0,
                        });
                    }
                }
                true
            }
        })
        .with_on_page_load_handler(move |event, loaded_url: String| match event {
            wry::PageLoadEvent::Started => {
                let nav_url = if is_neura && !loaded_url.starts_with("http") {
                    "neura://newtab".to_string()
                } else {
                    loaded_url
                };
                #[cfg(windows)]
                let _ = nav_url;
                #[cfg(not(windows))]
                {
                    let _ = proxy_load.send_event(AppEvent::ContentLoadStart {
                        tab_id: tab_id_str.clone(),
                        url: nav_url,
                        native: true,
                        nav_id: 0,
                    });
                }
            }
            wry::PageLoadEvent::Finished => {
                let nav_url = if is_neura && !loaded_url.starts_with("http") {
                    "neura://newtab".to_string()
                } else {
                    loaded_url
                };
                #[cfg(windows)]
                let _ = nav_url;
                #[cfg(not(windows))]
                {
                    let _ = proxy_load.send_event(AppEvent::ContentNav {
                        tab_id: tab_id_str.clone(),
                        url: nav_url.clone(),
                        title: String::new(),
                    });
                    let _ = proxy_load.send_event(AppEvent::ContentLoadEnd {
                        tab_id: tab_id_str.clone(),
                        start_url: nav_url.clone(),
                        url: nav_url,
                        nav_id: 0,
                    });
                }
            }
        });

    let wv = if is_neura {
        builder
            .with_web_context(web_context)
            .with_html(ui::new_tab::new_tab_html())
            .build()?
    } else {
        builder.with_web_context(web_context).build()?
    };
    let _ = wv.zoom(global_zoom);
    #[cfg(windows)]
    attach_context_menu_handler(&wv, proxy.clone(), tab_id.to_string());
    #[cfg(windows)]
    attach_accelerators(&wv, proxy.clone());
    #[cfg(windows)]
    attach_fullscreen_handler(&wv, proxy.clone());
    #[cfg(windows)]
    {
        attach_process_failed_handler(&wv, proxy.clone(), tab_id.to_string(), incognito);
        attach_navigation_handler(&wv, proxy.clone(), tab_id.to_string());
        if !tab_id.starts_with("__app__:") {
            MEDIA_IPC_KEYS.with(|m| {
                m.borrow_mut().insert(tab_id.to_string(), media_key.clone());
            });
            attach_media_document_handler(&wv, media_key, tab_id.to_owned());
        }
        if !incognito {
            attach_csp_translate_check(&wv, proxy.clone());
        }
        attach_title_handler(&wv, proxy.clone(), tab_id.to_string());
        attach_new_window_handler(&wv, proxy.clone(), incognito, Some(tab_id.to_string()), link_hint);
        if !tab_id.starts_with("__app__:") {
            attach_window_close_handler(&wv, proxy.clone(), tab_id.to_string());
        }
        attach_trust_handlers(
            &wv,
            state.trust.clone(),
            proxy.clone(),
            incognito,
            Some(tab_id.to_string()),
        );
        attach_native_dialog_handlers(&wv, proxy.clone(), tab_id.to_string());
        attach_permission_handler(&wv, proxy.clone(), tab_id.to_string(), incognito);
        attach_download_handler(&wv, proxy.clone(), tab_id.to_string(), (!incognito).then(||state.trust.clone()));
        attach_audio_playing_handler(&wv, proxy.clone(), tab_id.to_string());
        if !is_neura {
            attach_edge_identity(&wv, load_now.then_some(url));
        }
    }
    #[cfg(not(windows))]
    if !is_neura && load_now {
        let _ = wv.load_url(url);
    }

    tracing::info!(target: "ventus::nav", tab = %tab_id, url = %crate::utils::url::log_url(&url), load_now, incognito, "content WebView built");
    Ok(wv)
}

#[cfg(windows)]
unsafe fn read_pwstr(
    read: impl FnOnce(*mut wv2core::PWSTR) -> wv2core::Result<()>,
) -> String {
    let mut ptr = wv2core::PWSTR::null();
    if read(&mut ptr).is_ok() {
        take_pwstr(ptr)
    } else {
        String::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeContextCmd {
    SaveImage,
    CopyImage,
    PictureInPicture,
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct NativeSaveAsTracker {
    entries: HashMap<String, NativeSaveAsEntry>,
}

#[cfg(any(windows, test))]
struct NativeSaveAsEntry {
    expected_url: String,
    expires_at: std::time::Instant,
}

#[cfg(any(windows, test))]
impl NativeSaveAsTracker {
    const INITIAL_TTL: std::time::Duration = std::time::Duration::from_secs(300);
    const POST_FOCUS_TTL: std::time::Duration = std::time::Duration::from_secs(5);

    fn record(&mut self, tab_id: String, expected_url: String, now: std::time::Instant) {
        if expected_url.is_empty() {
            return;
        }
        self.entries.insert(
            tab_id,
            NativeSaveAsEntry {
                expected_url,
                expires_at: now + Self::INITIAL_TTL,
            },
        );
    }

    /// Consumes and returns `true` only when `tab_id` has an unexpired entry whose bound URL
    /// matches `download_url`. Unrelated downloads on the same tab cannot steal the token.
    fn take_matching(&mut self, tab_id: &str, download_url: &str, now: std::time::Instant) -> bool {
        self.entries.retain(|_, e| e.expires_at > now);
        let matches = self
            .entries
            .get(tab_id)
            .is_some_and(|e| !download_url.is_empty() && e.expected_url == download_url);
        if matches {
            self.entries.remove(tab_id);
        }
        matches
    }

    /// Once focus returns to the browser window (after the modal Save As dialog closes), cap
    /// remaining TTL so a cancelled Save As expires promptly while still allowing a just-saved
    /// `DownloadStarting` event to land.
    fn tighten_expiry_after_focus(&mut self, now: std::time::Instant) {
        let cap = now + Self::POST_FOCUS_TTL;
        self.entries.retain(|_, e| e.expires_at > now);
        for entry in self.entries.values_mut() {
            if entry.expires_at > cap {
                entry.expires_at = cap;
            }
        }
    }

    fn clear_tab(&mut self, tab_id: &str) {
        self.entries.remove(tab_id);
    }
}

#[cfg(windows)]
struct PendingContextMenu {
    tab_id: String,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ContextMenuRequestedEventArgs,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    save_image_cmd_id: Option<i32>,
    copy_image_cmd_id: Option<i32>,
    pip_cmd_id: Option<i32>,
    video_in_pip: bool,
    image_src: String,
}

#[cfg(windows)]
impl PendingContextMenu {
    fn complete_with_command(self, cmd_id: i32) -> bool {
        // `self` drops right after returning, so `Drop` completes the deferral outside any
        // `RefCell` borrow and after `SetSelectedCommandId` succeeds.
        unsafe { self.args.SetSelectedCommandId(cmd_id) }.is_ok()
    }
}

#[cfg(windows)]
impl Drop for PendingContextMenu {
    fn drop(&mut self) {
        let _ = unsafe { self.deferral.Complete() };
    }
}

#[cfg(windows)]
thread_local! {
    static PENDING_CONTEXT_MENU: std::cell::RefCell<Option<PendingContextMenu>> =
        const { std::cell::RefCell::new(None) };

    /// Tabs that just triggered WebView2's native "saveImageAs" command, bound to the image URL.
    /// WebView2 displays its own Chromium "Save As" dialog before firing `DownloadStarting` with
    /// the user's chosen `ResultFilePath`, so Ventus skips its own Save dialog only when the
    /// incoming download matches that tab and URL.
    static NATIVE_SAVE_AS_TABS: std::cell::RefCell<NativeSaveAsTracker> =
        std::cell::RefCell::new(NativeSaveAsTracker::default());
}

#[cfg(windows)]
fn replace_pending_context_menu(next: Option<PendingContextMenu>) {
    // Move the old value out of `with(...)` so `PendingContextMenu::drop` (which calls
    // `deferral.Complete()` on the STA UI thread) runs AFTER the `RefMut` borrow is released.
    let _prev = PENDING_CONTEXT_MENU.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), next));
}

#[cfg(windows)]
fn clear_pending_context_menu() {
    WAITING_MENU.take();
    replace_pending_context_menu(None);
}

#[cfg(not(windows))]
fn clear_pending_context_menu() {}

#[cfg(windows)]
fn clear_pending_context_menu_for_tab(tab_id: &str) {
    WAITING_MENU.with(|slot| slot.borrow_mut().take_if(|w| w.tab == tab_id));
    let _prev = PENDING_CONTEXT_MENU.with(|slot| slot.borrow_mut().take_if(|p| p.tab_id == tab_id));
    clear_native_save_as_for_tab(tab_id);
}

#[cfg(not(windows))]
fn clear_pending_context_menu_for_tab(_tab_id: &str) {}

#[cfg(windows)]
fn clear_native_save_as_for_tab(tab_id: &str) {
    NATIVE_SAVE_AS_TABS.with(|m| m.borrow_mut().clear_tab(tab_id));
}

#[cfg(not(windows))]
fn clear_native_save_as_for_tab(_tab_id: &str) {}

#[cfg(windows)]
fn tighten_native_save_as_expiry() {
    NATIVE_SAVE_AS_TABS.with(|m| {
        m.borrow_mut()
            .tighten_expiry_after_focus(std::time::Instant::now());
    });
}

#[cfg(not(windows))]
fn tighten_native_save_as_expiry() {}

#[cfg(windows)]
fn enrich_context_menu(tab_id: &str, image_src: &mut String, has_video: &mut bool, video_in_pip: &mut bool) {
    PENDING_CONTEXT_MENU.with(|slot| {
        let slot = slot.borrow();
        let Some(p) = slot.as_ref().filter(|p| p.tab_id == tab_id) else { return };
        if image_src.is_empty() && !p.image_src.is_empty() {
            image_src.clone_from(&p.image_src);
        }
        if !*has_video && p.pip_cmd_id.is_some() {
            *has_video = true;
            *video_in_pip = p.video_in_pip;
        }
    });
}

#[cfg(not(windows))]
fn enrich_context_menu(_: &str, _: &mut String, _: &mut bool, _: &mut bool) {}

#[cfg(windows)]
fn toggle_video_pip(wv: &WebView, tab_id: &str, from_subframe: bool) {
    if from_subframe {
        let _ = try_native_context_menu_cmd(tab_id, NativeContextCmd::PictureInPicture);
        return;
    }
    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        let _ = try_native_context_menu_cmd(tab_id, NativeContextCmd::PictureInPicture);
        return;
    };
    const TOGGLE_PIP_JS: &str = "(()=>{const v=window.__ventusPipTarget;\
        if(v&&document.pictureInPictureElement===v){return document.exitPictureInPicture().then(()=>true,()=>false);}\
        if(v&&v.isConnected){return v.requestPictureInPicture().then(()=>true,()=>false);}\
        return false;})()";
    let tab_cb = tab_id.to_string();
    if run_in_core(&core, TOGGLE_PIP_JS, true, move |res| {
        if res == "true" {
            clear_pending_context_menu_for_tab(&tab_cb);
        } else {
            let _ = try_native_context_menu_cmd(&tab_cb, NativeContextCmd::PictureInPicture);
        }
    })
    .is_err()
    {
        let _ = try_native_context_menu_cmd(tab_id, NativeContextCmd::PictureInPicture);
    }
}

#[cfg(not(windows))]
fn toggle_video_pip(_wv: &WebView, _tab_id: &str, _from_subframe: bool) {}

/// Consumes any held `PendingContextMenu` (completing its COM deferral outside the `RefCell`
/// borrow even on mismatch/fallback) and invokes the requested allowlisted native command when
/// available for `tab_id`.
#[cfg(windows)]
fn try_native_context_menu_cmd(tab_id: &str, cmd: NativeContextCmd) -> bool {
    let Some(pending) = PENDING_CONTEXT_MENU.with(|slot| slot.borrow_mut().take()) else {
        return false;
    };
    if pending.tab_id != tab_id {
        return false;
    }
    let cmd_id = match cmd {
        NativeContextCmd::SaveImage => pending.save_image_cmd_id,
        NativeContextCmd::CopyImage => pending.copy_image_cmd_id,
        NativeContextCmd::PictureInPicture => pending.pip_cmd_id,
    };
    let Some(cmd_id) = cmd_id else {
        return false;
    };
    if cmd == NativeContextCmd::SaveImage {
        let expected_url = pending.image_src.clone();
        NATIVE_SAVE_AS_TABS.with(|m| {
            m.borrow_mut()
                .record(tab_id.to_string(), expected_url, std::time::Instant::now());
        });
    }
    let ok = pending.complete_with_command(cmd_id);
    if !ok && cmd == NativeContextCmd::SaveImage {
        clear_native_save_as_for_tab(tab_id);
    }
    ok
}

#[cfg(not(windows))]
fn try_native_context_menu_cmd(_tab_id: &str, _cmd: NativeContextCmd) -> bool {
    false
}

#[cfg(windows)]
fn take_native_save_as_download(tab_id: &str, download_url: &str) -> bool {
    NATIVE_SAVE_AS_TABS.with(|m| {
        m.borrow_mut()
            .take_matching(tab_id, download_url, std::time::Instant::now())
    })
}

/// Intercepts WebView2's native `ContextMenuRequested` so Ventus keeps its own custom HTML
/// context menu while still being able to invoke Chromium's built-in `saveImageAs` and
/// `copyImage` handlers (with full browser cache, session cookies, `blob:` registry, and MIME
/// detection) via `SelectedCommandId`.
#[cfg(windows)]
fn attach_context_menu_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
) {
    use webview2_com::ContextMenuRequestedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2_11, COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND,
        COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE,
    };
    use wv2core::Interface;
    use wv2win::Win32::Foundation::{BOOL, POINT};

    let controller = wv.controller();
    let core: ICoreWebView2 = match unsafe { controller.CoreWebView2() } {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(target: "ventus::context", error = %e, "could not read WebView2 core");
            return;
        }
    };

    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |_sender, args| {
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            // Suppress Edge's built-in popup so Ventus's custom chrome menu owns the UI.
            args.SetHandled(BOOL::from(true))?;

            // Allowlist only specific built-in Chromium commands by name; never hardcode IDs.
            let mut save_image_cmd_id = None;
            let mut copy_image_cmd_id = None;
            let mut pip_cmd_id = None;
            let mut video_in_pip = false;
            if let Ok(items) = args.MenuItems() {
                let mut count = 0u32;
                if items.Count(&mut count).is_ok() {
                    for i in 0..count {
                        if let Ok(item) = items.GetValueAtIndex(i) {
                            let name = read_pwstr(|p| item.Name(p));
                            let mut cmd_id = 0i32;
                            if item.CommandId(&mut cmd_id).is_ok() {
                                match name.as_str() {
                                    "saveImageAs" => save_image_cmd_id = Some(cmd_id),
                                    "copyImage" => copy_image_cmd_id = Some(cmd_id),
                                    "pictureInPicture" => {
                                        let mut enabled = BOOL::from(true);
                                        let _ = item.IsEnabled(&mut enabled);
                                        if enabled.as_bool() {
                                            pip_cmd_id = Some(cmd_id);
                                            let mut checked = BOOL::default();
                                            if item.IsChecked(&mut checked).is_ok() {
                                                video_in_pip = checked.as_bool();
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }

            let mut is_main_frame = BOOL::from(true);
            let mut kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND::default();
            let mut link_url = String::new();
            let mut image_src = String::new();
            let mut selected_text = String::new();
            let mut page_url = String::new();

            if let Ok(target) = args.ContextMenuTarget() {
                let _ = target.IsRequestedForMainFrame(&mut is_main_frame);
                let _ = target.Kind(&mut kind);
                // The WebView2 159 runtime reports false even for the top frame.
                let frame_url = read_pwstr(|p| target.FrameUri(p));
                page_url = read_pwstr(|p| target.PageUri(p));
                if same_frame_url(&frame_url, &page_url) {
                    is_main_frame = BOOL::from(true);
                }

                let mut has_link = BOOL::default();
                if target.HasLinkUri(&mut has_link).is_ok() && has_link.as_bool() {
                    link_url = read_pwstr(|p| target.LinkUri(p));
                }
                // HasSourceUri is false for a picture in a frame, though its address is there.
                if kind == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE {
                    image_src = read_pwstr(|p| target.SourceUri(p));
                }
                let mut has_sel = BOOL::default();
                if target.HasSelection(&mut has_sel).is_ok() && has_sel.as_bool() {
                    selected_text = read_pwstr(|p| target.SelectionText(p))
                        .trim()
                        .chars()
                        .take(300)
                        .collect();
                }
            }

            clear_native_save_as_for_tab(&tab_id);
            if save_image_cmd_id.is_some() || copy_image_cmd_id.is_some() || pip_cmd_id.is_some() {
                let deferral = args.GetDeferral()?;
                replace_pending_context_menu(Some(PendingContextMenu {
                    tab_id: tab_id.clone(),
                    args: args.clone(),
                    deferral,
                    save_image_cmd_id,
                    copy_image_cmd_id,
                    pip_cmd_id,
                    video_in_pip,
                    image_src: image_src.clone(),
                }));
            } else {
                // No allowlisted native command to dispatch later — release any prior deferral
                // without acquiring a new one.
                replace_pending_context_menu(None);
            }

            // Main-frame right-clicks are opened by the page's contextmenu script (which also
            // captures Inspect target and text-editor state). Subframes / cross-origin iframes
            // intentionally do not run the content bridge script, so open the menu from here.
            if !is_main_frame.as_bool() {
                let mut pt = POINT::default();
                let _ = args.Location(&mut pt);
                let _ = proxy.send_event(AppEvent::ContentContextMenu {
                    tab_id: tab_id.clone(),
                    x: pt.x as f64,
                    y: pt.y as f64,
                    link_url,
                    image_src,
                    selected_text,
                    page_url,
                    can_back: false,
                    editor: None,
                    from_subframe: true,
                    has_video: pip_cmd_id.is_some(),
                    video_in_pip,
                    media: None,
                });
            }
        }
        Ok(())
    }));

    let mut token = Default::default();
    if let Err(e) = core
        .cast::<ICoreWebView2_11>()
        .and_then(|w| unsafe { w.add_ContextMenuRequested(&handler, &mut token) })
    {
        tracing::warn!(target: "ventus::context", error = %e, "could not attach ContextMenuRequested; disabling default context menu");
        if let Ok(settings) = unsafe { core.Settings() } {
            let _ = unsafe { settings.SetAreDefaultContextMenusEnabled(false) };
        }
    }
}

/// True when a context-menu frame URL is the page's own, ignoring the fragment.
/// shortcut: an iframe that loads the page's exact URL counts as the top frame and gets no menu.
/// Set by the patched vendor/wry on every IPC request.
const IPC_SOURCE_HEADER: &str = "x-webview2-source";

/// The page URL WebView2 reports for an IPC message. wry's `req.uri()` is "/" for
/// file:///C:/… and blob: pages, which http::Uri cannot parse.
fn ipc_source(req: &wry::http::Request<String>) -> String {
    req.headers()
        .get(IPC_SOURCE_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| req.uri().to_string())
}

fn ipc_source_host(req: &wry::http::Request<String>) -> String {
    url::Url::parse(&ipc_source(req))
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

fn same_frame_url(frame: &str, page: &str) -> bool {
    !frame.is_empty() && frame.split('#').next() == page.split('#').next()
}

#[cfg(test)]
mod same_frame_url_tests {
    #[test]
    fn only_the_page_url_is_the_top_frame() {
        let page = "https://web.whatsapp.com/#chat";
        assert!(super::same_frame_url("https://web.whatsapp.com/", page));
        assert!(!super::same_frame_url("https://web.whatsapp.com/frame.html", page));
        assert!(!super::same_frame_url("about:srcdoc", page));
        assert!(!super::same_frame_url("", ""));
    }

    #[test]
    fn ipc_source_reads_the_raw_page_url() {
        let src = include_str!("../../vendor/wry-0.38.2/src/webview2/mod.rs");
        assert!(src.contains(&format!("\"{}\"", super::IPC_SOURCE_HEADER)), "vendor/wry lost the source header patch");
        let page = "file:///C:/Users/me/page.html";
        let req = wry::http::Request::builder()
            .uri(page.parse::<wry::http::Uri>().unwrap_or_default())
            .header(super::IPC_SOURCE_HEADER, page)
            .body(String::new())
            .unwrap();
        assert_eq!(req.uri().to_string(), "/");
        assert_eq!(super::ipc_source(&req), page);

        let req = wry::http::Request::builder()
            .header(super::IPC_SOURCE_HEADER, "https://news.example/a?b")
            .body(r#"{"cmd":"translate_unavailable","host":"bank.example"}"#.to_string())
            .unwrap();
        assert_eq!(super::ipc_source_host(&req), "news.example");
    }
}

#[cfg(test)]
mod native_save_as_tests {
    use super::NativeSaveAsTracker;
    use std::time::{Duration, Instant};

    #[test]
    fn matches_only_bound_tab_and_url() {
        let mut tracker = NativeSaveAsTracker::default();
        let t0 = Instant::now();
        tracker.record("tab-1".into(), "https://img.example/a.webp".into(), t0);

        // Unrelated download on the same tab must NOT consume or steal the token.
        assert!(!tracker.take_matching("tab-1", "https://evil.example/payload.iso", t0));
        // Wrong tab must NOT match.
        assert!(!tracker.take_matching("tab-2", "https://img.example/a.webp", t0));
        // Exact tab + URL matches once and consumes the token.
        assert!(tracker.take_matching("tab-1", "https://img.example/a.webp", t0));
        assert!(!tracker.take_matching("tab-1", "https://img.example/a.webp", t0));
    }

    #[test]
    fn tightens_expiry_after_focus_return_and_clears_on_navigation() {
        let mut tracker = NativeSaveAsTracker::default();
        let t0 = Instant::now();
        tracker.record("tab-1".into(), "https://img.example/a.webp".into(), t0);

        // Still valid while modal Save As dialog is open (e.g. 60s later).
        let t_focus = t0 + Duration::from_secs(60);
        tracker.tighten_expiry_after_focus(t_focus);

        // Expires 5s after focus returns (e.g. user clicked Cancel).
        assert!(!tracker.take_matching(
            "tab-1",
            "https://img.example/a.webp",
            t_focus + Duration::from_secs(6)
        ));

        tracker.record("tab-1".into(), "https://img.example/b.webp".into(), t_focus);
        tracker.clear_tab("tab-1");
        assert!(!tracker.take_matching("tab-1", "https://img.example/b.webp", t_focus));
    }
}

// Web pages only get scripts through the functions below. `evaluate_script` and `ExecuteScript`
// count as a click in the page, which unlocks fullscreen, popups and file pickers.

fn eval_page(wv: &WebView, js: &str) {
    let _ = run_in_page(wv, js, false, |_| {});
}

/// For a script that stands for a real click: notification or media key.
fn eval_page_as_click(wv: &WebView, js: &str) {
    let _ = run_in_page(wv, js, true, |_| {});
}

/// `done` gets the script's value as JSON, "null" if it has none, as `ExecuteScript` does.
#[cfg(windows)]
fn run_in_page(
    wv: &WebView,
    js: &str,
    user_gesture: bool,
    done: impl FnOnce(String) + 'static,
) -> windows::core::Result<()> {
    run_in_core(&unsafe { wv.controller().CoreWebView2() }?, js, user_gesture, done)
}

#[cfg(windows)]
fn run_in_core(
    core: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
    js: &str,
    user_gesture: bool,
    done: impl FnOnce(String) + 'static,
) -> windows::core::Result<()> {
    let (method, _method_wide) = pcwstr("Runtime.evaluate");
    // returnByValue also keeps DevTools from holding on to returned objects.
    let params = serde_json::json!({
        "expression": js,
        "userGesture": user_gesture,
        "awaitPromise": true,
        "returnByValue": true,
    });
    let (params, _params_wide) = pcwstr(&params.to_string());
    let done = webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
        move |status, reply| {
            done(if status.is_ok() { evaluated_value(&reply) } else { "null".into() });
            Ok(())
        },
    ));
    unsafe { core.CallDevToolsProtocolMethod(method, params, &done) }
}

#[cfg(not(windows))]
fn run_in_page(
    view: &WebView,
    js: &str,
    _user_gesture: bool,
    done: impl Fn(String) + Send + 'static,
) -> wry::Result<()> {
    view.evaluate_script_with_callback(js, done)
}

/// The script's value in a DevTools `Runtime.evaluate` reply.
fn evaluated_value(reply: &str) -> String {
    serde_json::from_str::<serde_json::Value>(reply)
        .ok()
        .filter(|reply| reply.get("exceptionDetails").is_none())
        .and_then(|reply| reply.get("result")?.get("value").map(|value| value.to_string()))
        .unwrap_or_else(|| "null".into())
}

fn wake_content_webview(wv: &WebView) {
    let _ = wv.set_visible(true);
    #[cfg(windows)]
    if let Some(hwnd) = webview_hwnd(wv) {
        LAST_CONTENT_VISIBLE.with(|c| {
            c.borrow_mut().insert(hwnd, true);
        });
    }
    resume_content_webview(wv);
    eval_page(
        wv,
        "try{window.focus();window.dispatchEvent(new Event('focus'));window.dispatchEvent(new Event('resize'));document.dispatchEvent(new Event('visibilitychange'));}catch(_){ }",
    );
}

fn tab_keep_alive(
    tab: &crate::browser::tab::Tab,
    settings: &config::AppSettings,
    now_ms: i64,
) -> bool {
    tab.native_audio
        || tab.is_media_active
        || (now_ms - tab.last_media_active_at) < MEDIA_GRACE_MS
        || is_comm_app(&tab.url)
        || config::host_matches_keep_active(
            &tab.url,
            &settings.performance.always_keep_active_sites,
        )
        || tab_notifications_allowed(&tab.url, settings)
        || view_has_pip(&tab.id)
        || view_has_download(&tab.id)
        // A blob: address dies with the page that made it, so it may not load again.
        || tab.url.starts_with("blob:")
}

fn should_lower_tab_memory_on_minimize(
    tab: Option<&crate::browser::tab::Tab>,
    wv: &WebView,
    settings: &config::AppSettings,
    now_ms: i64,
) -> bool {
    webview_is_playing_audio(wv) != Some(true)
        && !tab.is_some_and(|t| tab_keep_alive(t, settings, now_ms))
}

fn suspend_all_for_minimize(
    chrome: &WebView,
    content_views: &HashMap<String, WebView>,
    app_panel_views: &HashMap<String, WebView>,
    state: &AppState,
) {
    clear_all_content_visibility_cache();
    let _ = chrome.set_visible(false);
    let low_memory = state.settings.performance.memory_saver_enabled;
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (id, wv) in content_views {
        let _ = wv.set_visible(false);
        if low_memory
            && should_lower_tab_memory_on_minimize(
                state.tab_manager.get_tab(id),
                wv,
                &state.settings,
                now_ms,
            )
        {
            set_content_memory_low(wv);
        }
    }
    for (panel, wv) in app_panel_views {
        let _ = wv.set_visible(false);
        if low_memory && !view_has_pip(&app_panel_id(panel))
            && webview_is_playing_audio(wv) != Some(true)
            && !wv.url().is_ok_and(|url| {
                is_comm_app(&url)
                    || tab_notifications_allowed(&url, &state.settings)
                    || config::host_matches_keep_active(
                        &url,
                        &state.settings.performance.always_keep_active_sites,
                    )
            })
        {
            set_content_memory_low(wv);
        }
    }
}

#[cfg(windows)]
fn set_content_memory_low(wv: &WebView) {
    let _ = wv.set_memory_usage_level(MemoryUsageLevel::Low);
}

#[cfg(not(windows))]
fn set_content_memory_low(_wv: &WebView) {}

#[cfg(windows)]
fn set_content_memory_normal(wv: &WebView) {
    let _ = wv.set_memory_usage_level(MemoryUsageLevel::Normal);
}

#[cfg(not(windows))]
fn set_content_memory_normal(_wv: &WebView) {}

#[cfg(windows)]
fn resume_content_webview(wv: &WebView) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_3};
    use wv2core::Interface;
    set_content_memory_normal(wv);
    let controller = wv.controller();
    let core: ICoreWebView2 = match unsafe { controller.CoreWebView2() } {
        Ok(c) => c,
        Err(_) => return,
    };
    let Ok(core3) = core.cast::<ICoreWebView2_3>() else {
        return;
    };
    unsafe {
        let _ = core3.Resume();
    }
}

#[cfg(not(windows))]
fn resume_content_webview(_wv: &WebView) {}

#[cfg(windows)]
fn sleep_content_webview(wv: &WebView) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_3};
    use webview2_com::TrySuspendCompletedHandler;
    use wv2core::Interface;
    set_content_memory_low(wv);
    let _ = wv.set_visible(false);
    let controller = wv.controller();
    let core: ICoreWebView2 = match unsafe { controller.CoreWebView2() } {
        Ok(c) => c,
        Err(_) => return false,
    };
    let Ok(core3) = core.cast::<ICoreWebView2_3>() else {
        return false;
    };
    let handler = TrySuspendCompletedHandler::create(Box::new(move |_err, _ok| Ok(())));
    unsafe { core3.TrySuspend(&handler).is_ok() }
}

#[cfg(not(windows))]
fn sleep_content_webview(_wv: &WebView) -> bool {
    false
}

struct TabTrim {
    changed: bool,
    discarded: usize,
    critical: bool,
    max_live: usize,
}

fn trim_tab_memory(
    chrome: &WebView,
    content_views: &mut HashMap<String, WebView>,
    content_hwnds: &mut HashMap<String, isize>,
    suspended_tabs: &mut HashSet<String>,
    load_watches: &mut HashMap<String, u64>,
    state: &mut AppState,
    free_mb: u64,
    commit_mb: u64,
    allow_idle: bool,
) -> TabTrim {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let enabled = state.settings.performance.memory_saver_enabled;
    let mode = state.settings.performance.memory_saver_mode;
    let critical = commit_mb <= CRITICAL_COMMIT_MB;
    let emergency_oom = critical || free_mb <= EMERGENCY_OOM_FREE_MB;
    let trim_critical = if enabled { critical } else { emergency_oom };
    let pressure_mb = free_mb.min(commit_mb);
    let under_pressure = critical || free_mb <= DISCARD_FREE_MB;
    let max_live = if !enabled && !emergency_oom {
        usize::MAX
    } else if !enabled {
        if commit_mb <= 256 || free_mb <= 192 {
            3
        } else {
            6
        }
    } else if under_pressure {
        max_live_webviews(mode, pressure_mb)
    } else {
        MAX_PRESERVED_WEBVIEWS
    };
    let active = state.tab_manager.active_tab_id.clone().unwrap_or_default();
    let mut changed = false;

    for tab in state.tab_manager.tabs.iter_mut() {
        if !suspended_tabs.contains(&tab.id) {
            if let Some(wv) = content_views.get(&tab.id) {
                match webview_is_playing_audio(wv) {
                    Some(true) => {
                        set_content_memory_normal(wv);
                        if !tab.native_audio || !tab.is_audio_playing {
                            tracing::info!(
                                target: "ventus::media",
                                tab = %tab.id,
                                url = %crate::utils::url::log_url(&tab.url),
                                "trim_tabs resynced native_audio=true from live WebView2 audio state"
                            );
                            tab.native_audio = true;
                            tab.is_audio_playing = true;
                            tab.played_media = true;
                            changed = true;
                        }
                    }
                    Some(false) => {
                        if tab.native_audio {
                            tracing::info!(
                                target: "ventus::media",
                                tab = %tab.id,
                                url = %crate::utils::url::log_url(&tab.url),
                                "trim_tabs resynced native_audio=false from live WebView2 audio state"
                            );
                            tab.native_audio = false;
                            tab.is_audio_playing = false;
                            changed = true;
                        }
                    }
                    None => {}
                }
            }
        }
        if tab.native_audio || tab.is_media_active {
            tab.last_media_active_at = now_ms;
        }
    }

    let keep_alive =
        |tab: &crate::browser::tab::Tab| tab_keep_alive(tab, &state.settings, now_ms);

    if enabled && allow_idle {
        let sleep_idle = suspend_idle_ms(mode, free_mb);
        let to_sleep: Vec<String> = state
            .tab_manager
            .tabs
            .iter()
            .filter(|tab| {
                tab.id != active
                    && !tab.is_neura_page()
                    && !tab.pinned
                    && !tab.is_essential
                    && tab.status != crate::browser::tab::TabStatus::Loading
                    && !keep_alive(tab)
                    && content_views.contains_key(&tab.id)
                    && !tab.sleeping
                    && !suspended_tabs.contains(&tab.id)
                    && (now_ms - tab.last_active_at) >= sleep_idle
            })
            .map(|tab| tab.id.clone())
            .collect();
        for id in to_sleep {
            if let Some(wv) = content_views.get(&id) {
                if sleep_content_webview(wv) {
                    if let Some(tab) = state.tab_manager.get_tab(&id) {
                        tracing::info!(
                            target: "ventus::perf",
                            tab = %id,
                            url = %crate::utils::url::log_url(&tab.url),
                            idle_ms = now_ms.saturating_sub(tab.last_active_at),
                            "tab suspended by memory saver"
                        );
                    }
                    suspended_tabs.insert(id.clone());
                    state.tab_manager.sleep_tab(&id);
                    changed = true;
                }
            }
        }
    }

    let allow_discard = under_pressure || mode == config::MemorySaverMode::Maximum;
    let discard_idle = if critical && free_mb > DISCARD_FREE_MB {
        if mode == config::MemorySaverMode::Maximum {
            20_000
        } else {
            EMERGENCY_DISCARD_IDLE_MS
        }
    } else {
        sleep_threshold_ms(mode, free_mb) as i64
    };
    let mut to_discard: Vec<String> = if enabled && allow_idle && allow_discard {
        state
            .tab_manager
            .tabs
            .iter()
            .filter(|tab| {
                tab.id != active
                    && !tab.is_neura_page()
                    && !tab.pinned
                    && !tab.is_essential
                    && (critical || tab.status != crate::browser::tab::TabStatus::Loading)
                    && !keep_alive(tab)
                    && content_views.contains_key(&tab.id)
                    && (now_ms - tab.last_active_at) >= discard_idle
            })
            .map(|tab| tab.id.clone())
            .collect()
    } else {
        Vec::new()
    };

    let live_after_idle = content_views.len().saturating_sub(to_discard.len());
    if live_after_idle > max_live {
        let need = live_after_idle - max_live;
        let mut extra: Vec<(String, bool, bool, bool, i64)> = state
            .tab_manager
            .tabs
            .iter()
            .filter(|tab| {
                tab.id != active
                    && state.held_content.as_ref().map(|h| h.tab_id.as_str()) != Some(tab.id.as_str())
                    && !tab.is_neura_page()
                    && (trim_critical || tab.status != crate::browser::tab::TabStatus::Loading)
                    && !keep_alive(tab)
                    && content_views.contains_key(&tab.id)
                    && !to_discard.iter().any(|id| id == &tab.id)
            })
            .map(|tab| {
                let protected = tab.pinned || tab.is_essential;
                let loading = tab.status == crate::browser::tab::TabStatus::Loading;
                let awake = !suspended_tabs.contains(&tab.id);
                (
                    tab.id.clone(),
                    protected,
                    loading,
                    awake,
                    tab.last_active_at,
                )
            })
            .collect();
        extra.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then(a.2.cmp(&b.2))
                .then(a.3.cmp(&b.3))
                .then(a.4.cmp(&b.4))
        });
        to_discard.extend(
            extra
                .into_iter()
                .take(need)
                .map(|(id, _, _, _, _)| id),
        );
    }

    to_discard.sort();
    to_discard.dedup();
    let discarded = to_discard.len();
    for id in to_discard {
        discard_content_view(
            &id,
            chrome,
            content_views,
            content_hwnds,
            suspended_tabs,
            load_watches,
            state,
        );
        changed = true;
    }
    if discarded > 0 {
        tracing::info!(
            target: "ventus::perf",
            discarded,
            live = content_views.len(),
            max_live,
            free_mb = if free_mb == u64::MAX { 0 } else { free_mb },
            commit_mb = if commit_mb == u64::MAX { 0 } else { commit_mb },
            critical = trim_critical,
            "tab memory trim discarded background content views"
        );
    }
    TabTrim {
        changed,
        discarded,
        critical: trim_critical,
        max_live,
    }
}

fn discard_content_view(
    id: &str,
    chrome: &WebView,
    content_views: &mut HashMap<String, WebView>,
    content_hwnds: &mut HashMap<String, isize>,
    suspended_tabs: &mut HashSet<String>,
    load_watches: &mut HashMap<String, u64>,
    state: &mut AppState,
) {
    #[cfg(windows)]
    {
        dismiss_tab_permissions(id, chrome);
        dismiss_tab_native_dialogs(id, chrome, true, true);
    }
    #[cfg(not(windows))]
    let _ = chrome;
    if let Some(tab) = state.tab_manager.get_tab(id) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        tracing::info!(
            target: "ventus::perf",
            tab = %id,
            url = %crate::utils::url::log_url(&tab.url),
            native_audio = tab.native_audio,
            is_media_active = tab.is_media_active,
            idle_ms = now_ms.saturating_sub(tab.last_active_at),
            "tab discarded by memory trim"
        );
    }
    if let Some(wv) = content_views.remove(id) {
        clear_pending_identity_load(&wv);
    }
    state.clear_held_content_if(id);
    if let Some(hwnd) = content_hwnds.remove(id) {
        clear_content_hwnd_caches(hwnd);
    }
    suspended_tabs.remove(id);
    clear_load_watches(load_watches, id);
    state.pending_nav_urls.remove(id);
    state.native_loads.remove(id);
    state.native_nav_ids.remove(id);
    state.load_progress.remove(id);
    state.nav_started_at.remove(id);
    let prefix = format!("{}\n", id);
    state
        .load_recoveries
        .retain(|key, _| !key.starts_with(&prefix));
    state
        .https_upgrades
        .retain(|key, _| !key.starts_with(&prefix));
    state.tab_manager.discard_tab(id);
}

fn spawn_smtc_artwork(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    https_only: bool,
    req: Option<(String, String)>,
) {
    let Some((tab_id, url)) = req else {
        return;
    };
    let proxy = proxy.clone();
    let ua = browser_user_agent();
    rt.spawn(async move {
        let png = crate::smtc::fetch_artwork_png(&url, https_only, &ua).await;
        let _ = proxy.send_event(AppEvent::MediaArtworkReady { tab_id, url, png });
    });
}

fn reconcile_media_controls(
    media_controls: &mut Option<crate::smtc::MediaControls>,
    content_views: &HashMap<String, WebView>,
    suspended_tabs: &HashSet<String>,
    app_panel_views: &HashMap<String, WebView>,
    app_panel_suspended: &HashSet<String>,
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    https_only: bool,
) {
    let Some(mc) = media_controls.as_mut() else {
        return;
    };
    while let Some(active) = mc.active_tab().map(str::to_string) {
        let alive = if let Some(panel) = active.strip_prefix("__app__:") {
            app_panel_views.contains_key(panel) && !app_panel_suspended.contains(panel)
        } else {
            content_views.contains_key(&active) && !suspended_tabs.contains(&active)
        };
        if alive {
            break;
        }
        let req = mc.clear_tab(&active);
        spawn_smtc_artwork(rt, proxy, https_only, req);
    }
}

fn clear_media_controls(media_controls: &mut Option<crate::smtc::MediaControls>) {
    if let Some(mc) = media_controls.as_mut() {
        mc.clear();
    }
}

fn teardown_content_view(
    id: &str,
    chrome: &WebView,
    content_views: &mut HashMap<String, WebView>,
    content_hwnds: &mut HashMap<String, isize>,
    suspended_tabs: &mut HashSet<String>,
    load_watches: &mut HashMap<String, u64>,
    state: &mut AppState,
    media_controls: &mut Option<crate::smtc::MediaControls>,
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
) {
    #[cfg(windows)]
    {
        dismiss_tab_permissions(id, chrome);
        dismiss_tab_native_dialogs(id, chrome, true, true);
    }
    #[cfg(not(windows))]
    let _ = chrome;
    if let Some(mc) = media_controls.as_mut() {
        let req = mc.clear_tab(id);
        spawn_smtc_artwork(rt, proxy, state.settings.privacy.https_only, req);
    }
    drop_content_view(content_views, id);
    state.clear_held_content_if(id);
    if let Some(hwnd) = content_hwnds.remove(id) {
        clear_content_hwnd_caches(hwnd);
    }
    suspended_tabs.remove(id);
    clear_load_watches(load_watches, id);
}

fn app_panel_id(url: &str) -> String {
    format!("__app__:{}", url)
}

fn sync_app_panel_views(
    app_panel_views: &HashMap<String, WebView>,
    suspended: &mut HashSet<String>,
    state: &AppState,
    window: &tao::window::Window,
    config: &LayoutConfig,
) {
    if app_panel_views.is_empty() {
        return;
    }
    let layout = AppLayout::calculate(
        layout_size(window, state),
        window.scale_factor(),
        state,
        config,
    );
    let active = if state.app_sidebar_open {
        state.app_panel_active.as_deref()
    } else {
        None
    };
    let allow_panel_sleep = state.settings.performance.memory_saver_enabled;
    for (url, wv) in app_panel_views {
        if Some(url.as_str()) == active {
            if let Some(rect) = layout.app_panel_body {
                set_content_bounds(wv, rect);
                let _ = wv.set_visible(true);
                if suspended.remove(url) {
                    resume_content_webview(wv);
                }
            }
        } else if allow_panel_sleep
            && !view_has_pip(&app_panel_id(url))
            && !wv.url().is_ok_and(|url| tab_notifications_allowed(&url, &state.settings))
        {
            if !suspended.contains(url) && sleep_content_webview(wv) {
                suspended.insert(url.clone());
            }
        } else {
            if suspended.remove(url) {
                resume_content_webview(wv);
            }
            let _ = wv.set_visible(false);
        }
    }
}

fn clear_tab_favicon(state: &mut AppState, tab_id: &str) {
    if let Some(tab) = state.tab_manager.tabs.iter_mut().find(|t| t.id == tab_id) {
        tab.favicon = None;
    }
}

fn begin_native_load(state: &mut AppState, chrome: &WebView, tab_id: &str) {
    clear_tab_favicon(state, tab_id);
    state.native_loads.remove(tab_id);
    state.native_nav_ids.remove(tab_id);
    state.tab_manager.set_tab_loading(tab_id, true);
    state.load_progress.insert(tab_id.to_string(), 0.0);
    // Mark the start of this app-initiated load (cold-start, omnibox, link open). The
    // ContentLoadStart handler takes an early-return for an already-loading tab, so without
    // this the load-duration timer would never start for these navigations.
    state
        .nav_started_at
        .insert(tab_id.to_string(), std::time::Instant::now());
    if state.tab_manager.active_tab_id.as_deref() == Some(tab_id) {
        state.set_content_cover(chrome, true);
        let _ = chrome.evaluate_script("window.__neura && window.__neura.startLoadProgress()");
    }
}

#[allow(clippy::too_many_arguments)]
fn build_woken_content_tab(
    tab_id: &str,
    url: &str,
    window: &tao::window::Window,
    chrome: &WebView,
    chrome_hwnd: Option<isize>,
    layout_config: &LayoutConfig,
    proxy_main: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    state: &mut AppState,
    content_views: &mut HashMap<String, WebView>,
    content_hwnds: &mut HashMap<String, isize>,
    content_web_context: &mut Option<wry::WebContext>,
    incognito_web_context: &mut Option<wry::WebContext>,
    shared_dl_dir: &std::sync::Arc<std::sync::Mutex<DownloadPrefs>>,
    browser_args: &str,
    ubol_dir: Option<&std::path::Path>,
    normal_ubol: &mut UbolGate,
    incognito_ubol: &mut UbolGate,
    startup_cookies: &[cookie_store::CookieRecord],
    cookies_restored: &mut bool,
    load_watches: &mut HashMap<String, u64>,
    load_watch_next: &mut u64,
) {
    if content_views.contains_key(tab_id) {
        return;
    }
    let is_incog = state.tab_manager.tab_is_incognito(tab_id);
    let layout = AppLayout::calculate(
        layout_size(window, state),
        window.scale_factor(),
        state,
        layout_config,
    );
    let ctx = if is_incog {
        incognito_web_context.as_mut().unwrap()
    } else {
        content_web_context.as_mut().unwrap()
    };
    match build_content_webview(
        window,
        tab_id,
        url,
        layout.content,
        proxy_main.clone(),
        ctx,
        is_incog,
        std::sync::Arc::clone(shared_dl_dir),
        state,
        browser_args,
        false,
    ) {
        Ok(wv) => {
            #[cfg(windows)]
            let hwnd = webview_hwnd(&wv);
            restore_startup_cookies(&wv, is_incog, startup_cookies, cookies_restored);
            content_views.insert(tab_id.to_string(), wv);
            state.tab_manager.wake_tab(tab_id);
            begin_native_load(state, chrome, tab_id);
            state.push_state_to_chrome(chrome);
            state.load_recoveries.remove(&app::load_key(tab_id, url));
            #[cfg(windows)]
            track_content_hwnd(hwnd, tab_id, content_hwnds);
            #[cfg(not(windows))]
            let _ = &mut *content_hwnds;
            apply_layout(
                chrome,
                chrome_hwnd,
                content_views,
                state,
                layout_config,
                window,
            );
            if let Some(wv) = content_views.get(tab_id) {
                let _ = wv.focus();
            }
            tracing::info!(
                target: "ventus::session",
                tab = %tab_id,
                url = %crate::utils::url::log_url(&url),
                "[SESSION] woke sleeping/restored tab: content WebView built OK (deferred)"
            );
            load_url_or_gate_ubol(
                content_views,
                tab_id,
                url,
                state,
                normal_ubol,
                incognito_ubol,
                ubol_dir,
                window,
                proxy_main,
                rt,
                incognito_web_context,
                shared_dl_dir,
                browser_args,
                load_watches,
                load_watch_next,
            );
        }
        Err(e) => tracing::error!(
            target: "ventus::session",
            tab = %tab_id,
            url = %crate::utils::url::log_url(&url),
            error = %e,
            "[SESSION] deferred wake build FAILED — tab stays black. 0x800700AA = profile still locked"
        ),
    }
}

/// Clears any matching deferred wake request and wakes a sleeping/discarded tab once its
/// content WebView exists. Returns true when tab state changed and chrome needs an update.
fn wake_tab_after_content_insert(
    tab_manager: &mut browser::tab_manager::TabManager,
    tab_id: &str,
    pending_wake_build: &mut Option<(String, String)>,
) -> bool {
    if pending_wake_build
        .as_ref()
        .is_some_and(|(id, _)| id == tab_id)
    {
        *pending_wake_build = None;
    }
    let was_asleep = tab_manager
        .get_tab(tab_id)
        .is_some_and(|tab| tab.sleeping || tab.discarded);
    if was_asleep {
        tab_manager.wake_tab(tab_id);
    }
    was_asleep
}

fn finish_content_view_insert(
    state: &mut AppState,
    chrome: &WebView,
    tab_id: &str,
    pending_wake_build: &mut Option<(String, String)>,
) {
    if wake_tab_after_content_insert(&mut state.tab_manager, tab_id, pending_wake_build) {
        state.push_state_to_chrome(chrome);
    }
}

#[derive(Clone)]
struct DownloadPrefs {
    dir: std::path::PathBuf,
    ask: bool,
}

fn download_prefs_from_settings(settings: &config::AppSettings) -> DownloadPrefs {
    DownloadPrefs {
        dir: download_dir_from_settings(settings),
        ask: settings.downloads.ask_where_to_save,
    }
}

fn webview_args(settings: &config::AppSettings) -> String {
    // NOTE: do NOT disable "msPdfOOUI" — on current WebView2 runtimes that makes the
    // built-in PDF viewer render blank/stuck, breaking file:// PDF tabs (the "Read PDF"
    // feature). Keeping it enabled also restores the PDF toolbar (zoom/print/download).
    // "msWebOOUI" only governs web overlay UI (web capture/select) and is safe to disable.
    // DeviceBoundSessions / EnableBoundSessionCredentials run inside the network service and
    // only Google properties exercise them today. In an embedded WebView2 host the binding can
    // never complete - `Network/Device Bound Sessions` stays empty - and the network service
    // aborts with 0x80000003 on signed-in Google traffic, which is where every observed crash
    // came from. Turning them off costs nothing here because the feature was never working.
    let disable_features = vec![
        "msWebOOUI".to_string(),
        "SleepingTabs".to_string(),
        "AutoDiscardTabs".to_string(),
        "DeviceBoundSessions".to_string(),
        "EnableBoundSessionCredentials".to_string(),
        "HardwareMediaKeyHandling".to_string(),
    ];
    let mut enable_features = vec!["ParallelDownloading".to_string()];
    let total_mb = crate::utils::sysinfo::total_memory_mb();
    let low_spec = total_mb > 0 && total_mb <= 4096;
    let very_low_spec = total_mb > 0 && total_mb <= 2048;
    let (disk_cache, media_cache) = if low_spec {
        (268435456u64, 134217728u64)
    } else {
        (1073741824u64, 536870912u64)
    };
    let mut args = vec![
        "--no-first-run".to_string(),
        format!("--disk-cache-size={}", disk_cache),
        format!("--media-cache-size={}", media_cache),
    ];
    if very_low_spec {
        args.push("--renderer-process-limit=4".to_string());
    }
    if settings.privacy.block_third_party_cookies {
        args.push("--webview-force-disable-3pcs".to_string());
    }
    if let Some((mode, template)) = settings.privacy.secure_dns_config() {
        args.push("--enable-async-dns".to_string());
        args.push(format!("--dns-over-https-mode={}", mode.as_arg()));
        if let Some(url) = template {
            enable_features.push(doh_feature_arg(&url, &mode));
            args.push(format!("--dns-over-https-templates={}", url));
        }
    }
    if !disable_features.is_empty() {
        args.push(format!("--disable-features={}", disable_features.join(",")));
    }
    if !enable_features.is_empty() {
        args.push(format!("--enable-features={}", enable_features.join(",")));
    }
    // Omitting `--user-agent` keeps the UA string consistent across pages, workers, service
    // workers, iframes, and popups. Per-WebView CDP overrides Client Hints on page targets
    // (Service and Shared Workers still expose native WebView2 Client Hints).
    args.join(" ")
}

/// Native WebView2/Edge User-Agent for requests Ventus makes outside a WebView (downloads, sync).
fn browser_user_agent() -> String {
    static UA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    UA.get_or_init(|| {
        let (_, reduced, _) = chromium_versions();
        user_agent_for(&reduced)
    })
    .clone()
}

/// Clean reduced Microsoft Edge User-Agent (without a custom brand token that breaks Client Hints).
fn user_agent_for(reduced: &str) -> String {
    format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{reduced} Safari/537.36 Edg/{reduced}"
    )
}

const CHROME_IDENTITY_MIN_MAJOR: u32 = 120;
const CHROME_IDENTITY_FALLBACK_MAJOR: &str = "149";
const CHROME_IDENTITY_FALLBACK_FULL: &str = "149.0.0.0";

#[cfg(any(windows, test))]
fn live_chromium_versions() -> Option<(String, String, String)> {
    static VERSIONS: std::sync::OnceLock<Option<(String, String, String)>> =
        std::sync::OnceLock::new();
    VERSIONS
        .get_or_init(|| {
            let raw = wry::webview_version().ok()?;
            let versions = chromium_versions_from_raw(&raw)?;
            let major = versions.2.parse::<u32>().ok()?;
            (major >= CHROME_IDENTITY_MIN_MAJOR).then_some(versions)
        })
        .clone()
}

fn chromium_versions() -> (String, String, String) {
    static VERSIONS: std::sync::OnceLock<(String, String, String)> = std::sync::OnceLock::new();
    VERSIONS
        .get_or_init(|| {
            let raw = wry::webview_version().ok().unwrap_or_default();
            chromium_identity_versions(&raw)
        })
        .clone()
}

fn chromium_identity_versions(raw: &str) -> (String, String, String) {
    let Some(versions) = chromium_versions_from_raw(raw) else {
        return chrome_identity_fallback();
    };
    let major = versions.2.parse::<u32>().unwrap_or(0);
    if major < CHROME_IDENTITY_MIN_MAJOR {
        return chrome_identity_fallback();
    }
    versions
}

fn chrome_identity_fallback() -> (String, String, String) {
    (
        CHROME_IDENTITY_FALLBACK_FULL.to_string(),
        CHROME_IDENTITY_FALLBACK_FULL.to_string(),
        CHROME_IDENTITY_FALLBACK_MAJOR.to_string(),
    )
}

fn chromium_versions_from_raw(raw: &str) -> Option<(String, String, String)> {
    let tokens = raw
        .trim()
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|p| p.trim_matches('.'))
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .collect::<Vec<_>>();
    let version = tokens
        .iter()
        .find(|p| p.contains('.'))
        .or_else(|| tokens.first())?;
    let parts = version
        .split('.')
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        .take(4)
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let Some(major) = parts.first().cloned() else {
        return None;
    };
    let mut full = parts;
    while full.len() < 4 {
        full.push("0".to_string());
    }
    Some((full.join("."), format!("{major}.0.0.0"), major))
}

fn doh_feature_arg(url: &str, mode: &config::SecureDnsMode) -> String {
    let fallback = matches!(mode, config::SecureDnsMode::Automatic);
    let encoded_url: String = url::form_urlencoded::byte_serialize(url.as_bytes()).collect();
    format!("DnsOverHttps:Fallback/{fallback}/Templates/{encoded_url}")
}

fn file_size(path: &std::path::Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

fn log_profile_health(data_dir: &std::path::Path, profile_root: &std::path::Path) {
    let local_state = profile_root.join("EBWebView").join("Local State");
    let cookies_db = profile_root
        .join("EBWebView")
        .join("Default")
        .join("Network")
        .join("Cookies");
    let bytes = file_size(&local_state);
    let cookies_bytes = file_size(&cookies_db);
    let backup_bytes = file_size(&data_dir.join("cookie_store.db"));

    match utils::platform::read_json(&local_state) {
        Ok(None) => tracing::info!(
            target: "ventus::profile",
            cookies_db_bytes = ?cookies_bytes,
            backup_db_bytes = ?backup_bytes,
            "[PROFILE] no WebView2 Local State yet — fresh profile, WebView2 will mint a cookie key"
        ),
        Ok(Some(state)) => {
            let has_os_crypt = state.get("os_crypt").is_some();
            let keys = state.as_object().map(|o| o.len()).unwrap_or(0);
            if has_os_crypt {
                tracing::info!(
                    target: "ventus::profile",
                    bytes = ?bytes,
                    keys,
                    cookies_db_bytes = ?cookies_bytes,
                    backup_db_bytes = ?backup_bytes,
                    "[PROFILE] WebView2 Local State healthy — cookie key present"
                );
            } else {
                tracing::error!(
                    target: "ventus::autolog",
                    bytes = ?bytes,
                    keys,
                    cookies_db_bytes = ?cookies_bytes,
                    backup_db_bytes = ?backup_bytes,
                    "[PROFILE] WebView2 Local State has NO os_crypt — every saved cookie is about to become undecryptable"
                );
            }
        }
        Err(err) => tracing::error!(
            target: "ventus::autolog",
            bytes = ?bytes,
            cookies_db_bytes = ?cookies_bytes,
            backup_db_bytes = ?backup_bytes,
            error = %err,
            "[PROFILE] WebView2 Local State unreadable — leaving it alone so the cookie key survives"
        ),
    }

    let key_file = data_dir.join("Local State.json");
    match utils::platform::read_json(&key_file) {
        Ok(None) => tracing::info!(target: "ventus::profile", "[PROFILE] no Ventus key file yet"),
        Ok(Some(state)) => tracing::info!(
            target: "ventus::profile",
            has_key = state.get("os_crypt").is_some(),
            "[PROFILE] Ventus key file readable"
        ),
        Err(err) => tracing::error!(
            target: "ventus::autolog",
            error = %err,
            "[PROFILE] Ventus key file unreadable — cookie backups and saved passwords stay locked this session"
        ),
    }
}

fn sync_webview_secure_dns_prefs(profile_root: &std::path::Path, settings: &config::AppSettings) {
    if let Err(err) = write_webview_secure_dns_prefs(profile_root, settings) {
        tracing::error!(
            target: "ventus::autolog",
            profile = %profile_root.display(),
            error = %err,
            "secure_dns: left WebView2 Local State untouched — it holds the cookie encryption key"
        );
    }
}

fn write_webview_secure_dns_prefs(
    profile_root: &std::path::Path,
    settings: &config::AppSettings,
) -> anyhow::Result<()> {
    let local_state_path = profile_root.join("EBWebView").join("Local State");
    let existing = utils::platform::read_json(&local_state_path)?;
    let mut local_state = existing
        .clone()
        .unwrap_or_else(|| serde_json::json!({}));
    apply_secure_dns_local_state(&mut local_state, settings);
    apply_webview_privacy_local_state(&mut local_state, settings);
    if existing.as_ref() == Some(&local_state) {
        return Ok(());
    }
    utils::platform::write_json_atomic(&local_state_path, &local_state)
}

fn apply_secure_dns_local_state(
    local_state: &mut serde_json::Value,
    settings: &config::AppSettings,
) {
    let config = settings.privacy.secure_dns_config();
    let enabled = config.is_some();
    let (mode, templates, fallback) = match config {
        Some((mode, template)) => {
            let fallback =
                template.is_some() && matches!(mode, config::SecureDnsMode::Automatic);
            (mode.as_arg(), template.unwrap_or_default(), fallback)
        }
        None => ("off", String::new(), false),
    };

    let dns_prefs = json_object_child(local_state, "dns_over_https");
    dns_prefs.insert("mode".into(), serde_json::Value::String(mode.to_string()));
    dns_prefs.insert("templates".into(), serde_json::Value::String(templates));
    dns_prefs.insert(
        "automatic_mode_fallback_to_doh".into(),
        serde_json::Value::Bool(fallback),
    );

    let async_dns = json_object_child(local_state, "async_dns");
    async_dns.insert("enabled".into(), serde_json::Value::Bool(enabled));
}

fn apply_webview_privacy_local_state(
    local_state: &mut serde_json::Value,
    settings: &config::AppSettings,
) {
    let profile = json_object_child(local_state, "profile");
    profile.insert(
        "block_third_party_cookies".into(),
        serde_json::Value::Bool(settings.privacy.block_third_party_cookies),
    );
    profile.insert(
        "cookie_controls_mode".into(),
        serde_json::Value::Number(serde_json::Number::from(
            if settings.privacy.block_third_party_cookies {
                1
            } else {
                0
            },
        )),
    );
}

fn json_object_child<'a>(
    value: &'a mut serde_json::Value,
    key: &str,
) -> &'a mut serde_json::Map<String, serde_json::Value> {
    if !value.is_object() {
        *value = serde_json::json!({});
    }
    let root = value.as_object_mut().expect("JSON value is an object");
    let child = root
        .entry(key.to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !child.is_object() {
        *child = serde_json::json!({});
    }
    child.as_object_mut().expect("JSON child is an object")
}

fn download_dir_from_settings(settings: &config::AppSettings) -> std::path::PathBuf {
    let configured = settings.downloads.default_folder.trim();
    if !configured.is_empty() {
        return std::path::PathBuf::from(configured);
    }
    directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(|path| path.to_path_buf()))
        .unwrap_or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(std::path::PathBuf::from)
                .map(|home| home.join("Downloads"))
                .unwrap_or_else(|| std::path::PathBuf::from("Downloads"))
        })
}

fn load_settings(conn: &rusqlite::Connection) -> config::AppSettings {
    let raw = settings_store::get_raw(conn, "app_settings");
    if let Err(err) = &raw {
        tracing::error!("settings: read failed: {err}");
    }
    // After a failed read the stored copy may be fine, so it is not written over.
    let may_write = raw.is_ok();
    let stored: serde_json::Value = raw
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let mut dirty = <config::AppSettings as serde::Deserialize>::deserialize(&stored).is_err();
    let mut settings = config::AppSettings::from_stored(&stored);
    if let Some(v) = settings_store::get::<String>(conn, "homepage").unwrap_or(None) {
        let norm = app::normalize_homepage(&v);
        if settings.homepage != norm {
            settings.homepage = norm;
            dirty = true;
        }
    }
    if let Some(v) = settings_store::get::<String>(conn, "download_path").unwrap_or(None) {
        if settings.downloads.default_folder != v {
            settings.downloads.default_folder = v;
            dirty = true;
        }
    }
    if let Some(v) = settings_store::get::<bool>(conn, "ask_where_to_save").unwrap_or(None) {
        if settings.downloads.ask_where_to_save != v {
            settings.downloads.ask_where_to_save = v;
            dirty = true;
        }
    }
    if let Some(v) = settings_store::get::<String>(conn, "startup_behavior").unwrap_or(None) {
        let next = match v.as_str() {
            "last_session" => config::StartupBehavior::LastSession,
            "home_page" | "specific_pages" => config::StartupBehavior::HomePage,
            _ => config::StartupBehavior::NewTab,
        };
        if std::mem::discriminant(&settings.startup_behavior) != std::mem::discriminant(&next) {
            settings.startup_behavior = next;
            dirty = true;
        }
    }
    let migrated_new_tab_background =
        settings_store::get::<bool>(conn, "new_tab_background_default_migrated")
            .unwrap_or(None)
            .unwrap_or(false);
    if !migrated_new_tab_background {
        if settings.new_tab.wallpaper_source == "nature"
            && settings.new_tab.wallpaper_url.trim().is_empty()
            && settings.new_tab.wallpaper_data.trim().is_empty()
        {
            settings.new_tab.wallpaper_source = "none".to_string();
            settings.new_tab.show_background = false;
            dirty = true;
        }
        let _ = settings_store::set(conn, "new_tab_background_default_migrated", &true);
    }
    // Auto-hide is the default mode and used to do nothing with horizontal tabs. Whoever already
    // uses them never chose to hide the bar, so it stays until they do.
    if settings_store::get::<bool>(conn, "horizontal_auto_hide_migrated")
        .unwrap_or(None)
        .is_none()
    {
        let appearance = &mut settings.appearance;
        if matches!(appearance.tab_layout, config::TabLayout::Horizontal)
            && matches!(appearance.sidebar_mode, config::SidebarMode::AutoHide)
        {
            appearance.sidebar_mode = config::SidebarMode::Expanded;
            dirty = true;
        }
        let _ = settings_store::set(conn, "horizontal_auto_hide_migrated", &true);
    }
    let normalized_home = app::normalize_homepage(&settings.homepage);
    if settings.homepage != normalized_home {
        settings.homepage = normalized_home;
        dirty = true;
    }
    if dirty && may_write {
        let _ = settings_store::set(conn, "app_settings", &settings);
    }
    settings
}

#[cfg(test)]
mod load_settings_tests {
    use super::*;

    #[test]
    fn updating_keeps_the_bar_of_horizontal_tabs_until_auto_hide_is_chosen() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut settings = config::AppSettings::default();
        settings.appearance.tab_layout = config::TabLayout::Horizontal;
        settings_store::set(&conn, "app_settings", &settings).unwrap();
        let mode = || load_settings(&conn).appearance.sidebar_mode;
        assert!(matches!(mode(), config::SidebarMode::Expanded));

        // Chosen after the update.
        settings_store::set(&conn, "app_settings", &settings).unwrap();
        assert!(matches!(mode(), config::SidebarMode::AutoHide));
    }

    #[test]
    fn one_unreadable_setting_does_not_reset_the_others() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        settings_store::set(&conn, "new_tab_background_default_migrated", &true).unwrap();
        let mut settings = config::AppSettings::default();
        settings.beta_channel = true;
        settings.dev.enabled = true;
        settings.ai.system_prompt = "Be brief".into();
        settings.sidebar_width = 300;
        let permissions = &mut settings.privacy.site_permissions;
        permissions.insert("https://a.test".into(), Default::default());
        settings.privacy.ad_blocker_exceptions = vec!["b.test".into()];
        let mut stored = serde_json::to_value(&settings).unwrap();
        // Versions up to 1.0.48 left nulls behind. An older version may not know a newer choice.
        stored["sync"] = serde_json::Value::Null;
        stored["ai"]["outside"] = serde_json::Value::Null;
        stored["appearance"]["sidebar_mode"] = "from_the_future".into();
        stored["privacy"]["site_permissions"]["https://c.test"] = 5.into();
        let sites = &mut stored["privacy"]["ad_blocker_exceptions"];
        sites.as_array_mut().unwrap().insert(0, 5.into());
        settings_store::set(&conn, "app_settings", &stored).unwrap();

        let loaded = serde_json::to_value(load_settings(&conn)).unwrap();
        assert_eq!(loaded, serde_json::to_value(&settings).unwrap());
        // The stored copy is repaired too.
        let stored = settings_store::get::<config::AppSettings>(&conn, "app_settings").unwrap();
        assert_eq!(serde_json::to_value(stored).unwrap(), loaded);
    }
}

#[cfg(windows)]
fn encrypt_app_storage(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::Storage::FileSystem::{
            EncryptFileW, GetFileAttributesW, FILE_ATTRIBUTE_ENCRYPTED, INVALID_FILE_ATTRIBUTES,
        },
    };

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    unsafe {
        let attrs = GetFileAttributesW(PCWSTR(wide.as_ptr()));
        if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_ENCRYPTED.0) != 0 {
            return;
        }
        if let Err(err) = EncryptFileW(PCWSTR(wide.as_ptr())) {
            tracing::debug!(
                "storage encryption unavailable for {}: {}",
                path.display(),
                err
            );
        }
    }
}

#[cfg(not(windows))]
fn encrypt_app_storage(_path: &std::path::Path) {}

fn unique_download_path(download_dir: &std::path::Path, filename: &str) -> std::path::PathBuf {
    let clean_name = if filename.trim().is_empty() {
        "download"
    } else {
        filename
    };
    browser::downloads::unique_path(download_dir.join(clean_name))
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires a Windows desktop and the WebView2 runtime"]
fn background_tab_mute_survives_navigation_and_webview_recreation() -> anyhow::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
    use wv2core::Interface;

    fn is_muted(view: &WebView) -> anyhow::Result<bool> {
        unsafe {
            let core = view
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_8>()?;
            let mut muted = Default::default();
            core.IsMuted(&mut muted)?;
            Ok(muted.as_bool())
        }
    }

    let root = std::env::temp_dir().join(format!("ventus-mute-{}", uuid::Uuid::new_v4()));
    let conn = database::in_memory()?;
    migrations::run(&conn)?;
    let mut state = AppState::new(
        conn,
        Default::default(),
        &root,
        "test".into(),
        "test".into(),
    );
    let target = state.tab_manager.active_tab_id.clone().unwrap();
    let active = state.tab_manager.new_tab(None).id.clone();
    let events = EventLoopBuilder::<AppEvent>::with_user_event()
        .with_any_thread(true)
        .build();
    let window = WindowBuilder::new().with_visible(false).build(&events)?;
    let mut ctx = wry::WebContext::new(Some(root.join("webview")));
    let chrome = WebViewBuilder::new_as_child(&window)
        .with_web_context(&mut ctx)
        .with_additional_browser_args(String::new())
        .build()?;
    let mut build = |state: &AppState, id: &str| {
        build_content_webview(
            &window,
            id,
            "about:blank",
            Rect::default(),
            events.create_proxy(),
            &mut ctx,
            false,
            Arc::new(Mutex::new(download_prefs_from_settings(&state.settings))),
            state,
            "",
            false,
        )
    };
    let mut views = HashMap::from([
        (active.clone(), build(&state, &active)?),
        (target.clone(), build(&state, &target)?),
    ]);
    let toggle = |state: &mut AppState, views: &HashMap<String, WebView>| {
        let command = ChromeCommand::MuteTab {
            tab_id: target.clone(),
        };
        let Some(TabAction::SetTabMuted { tab_id, muted }) =
            app::handle_chrome_command(command, state, &chrome)
        else {
            panic!("expected a tab mute action");
        };
        apply_tab_mute(state, views, &tab_id, muted)
    };
    toggle(&mut state, &views)?;
    assert!(is_muted(&views[&target])?);
    assert!(!is_muted(&views[&active])?);

    handle_app_event_inner(
        AppEvent::ContentLoadStart {
            tab_id: target.clone(),
            url: "https://example.test/next".into(),
            native: true,
            nav_id: 1,
        },
        &mut state,
        &chrome,
    );
    assert!(state.tab_manager.get_tab(&target).unwrap().is_muted);
    views.remove(&target);
    views.insert(target.clone(), build(&state, &target)?);
    assert!(is_muted(&views[&target])?);
    toggle(&mut state, &views)?;
    assert!(!is_muted(&views[&target])?);
    assert!(!is_muted(&views[&active])?);
    drop(views);
    drop(chrome);
    drop(ctx);
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}

#[cfg(test)]
mod minimize_memory_tests {
    use super::*;

    fn sample_tab(url: &str) -> crate::browser::tab::Tab {
        crate::browser::tab::Tab::new("ws", url)
    }

    #[test]
    fn tab_keep_alive_protects_media_comm_and_always_active_sites() {
        let now_ms = 1_000_000;
        let mut settings = config::AppSettings::default();

        let idle = sample_tab("https://example.com");
        assert!(!tab_keep_alive(&idle, &settings, now_ms));
        set_pip_owner(&idle.id, Some(1), true);
        set_pip_owner(&idle.id, Some(2), true);
        set_pip_owner(&idle.id, Some(1), false);
        assert!(tab_keep_alive(&idle, &settings, now_ms));
        set_pip_owner(&idle.id, Some(2), false);
        set_pip_owner(&idle.id, None, true);
        assert!(tab_keep_alive(&idle, &settings, now_ms));
        set_pip_owner(&idle.id, None, false);
        assert!(!tab_keep_alive(&idle, &settings, now_ms));

        let mut native_audio = sample_tab("https://music.youtube.com/watch?v=1");
        native_audio.native_audio = true;
        assert!(tab_keep_alive(&native_audio, &settings, now_ms));

        let mut media_active = sample_tab("https://music.youtube.com/watch?v=2");
        media_active.is_media_active = true;
        assert!(tab_keep_alive(&media_active, &settings, now_ms));

        let mut in_grace = sample_tab("https://music.youtube.com/watch?v=3");
        in_grace.last_media_active_at = now_ms - (MEDIA_GRACE_MS - 1);
        assert!(tab_keep_alive(&in_grace, &settings, now_ms));

        let mut past_grace = sample_tab("https://music.youtube.com/watch?v=4");
        past_grace.last_media_active_at = now_ms - MEDIA_GRACE_MS;
        assert!(!tab_keep_alive(&past_grace, &settings, now_ms));

        settings.performance.always_keep_active_sites = vec!["music.youtube.com".into()];
        assert!(tab_keep_alive(&past_grace, &settings, now_ms));

        let comm = sample_tab("https://web.whatsapp.com/");
        assert!(tab_keep_alive(&comm, &settings, now_ms));

        let blob = sample_tab("blob:https://example.com/123");
        assert!(tab_keep_alive(&blob, &settings, now_ms));
    }

    #[test]
    fn wake_tab_after_content_insert_wakes_and_clears_matching_pending_wake() {
        let mut tabs = browser::tab_manager::TabManager::new();
        let main_ws = tabs.active_workspace_id.clone();
        let work_ws = tabs.add_workspace("Work", false, None).id.clone();
        tabs.switch_workspace(&work_ws);
        let work_tab = tabs.new_tab(Some("https://work.example")).id.clone();
        tabs.switch_workspace(&main_ws);
        tabs.new_tab(Some("https://main.example"));

        tabs.discard_inactive_web_tabs();
        assert!(tabs.switch_workspace(&work_ws));
        let active_id = tabs.active_tab_id.clone().unwrap();
        assert_eq!(active_id, work_tab);
        assert!(tabs.get_tab(&work_tab).unwrap().discarded);

        let mut pending = Some((work_tab.clone(), "https://work.example".to_string()));
        assert!(wake_tab_after_content_insert(
            &mut tabs,
            &work_tab,
            &mut pending
        ));
        let woke = tabs.get_tab(&work_tab).unwrap();
        assert!(!woke.sleeping && !woke.discarded);
        assert!(pending.is_none());

        let mut other_pending = Some(("other".to_string(), "https://other.example".to_string()));
        assert!(!wake_tab_after_content_insert(
            &mut tabs,
            &work_tab,
            &mut other_pending
        ));
        assert_eq!(
            other_pending.as_ref().map(|(id, _)| id.as_str()),
            Some("other")
        );
    }

    #[test]
    fn sanitize_resource_failure_strips_sensitive_url_parts_and_redacts_incognito() {
        let payload = serde_json::json!({
            "resource_type": "stylesheet",
            "host": "https://user:secret@gitlab.solecode.tech:8443/assets/app.css?token=abc#frag",
            "same_host": true,
            "status": 0,
            "duration_ms": 342,
            "protocol": "h2",
            "source": "dom_error"
        });
        let info = sanitize_resource_failure(&payload, false).expect("valid stylesheet failure");
        assert_eq!(info.resource_type, "stylesheet");
        assert_eq!(info.host, "gitlab.solecode.tech");
        assert!(info.same_host);
        assert_eq!(info.status, 0);
        assert_eq!(info.duration_ms, 342);
        assert_eq!(info.protocol, "h2");
        assert_eq!(info.source, "dom_error");

        let priv_info =
            sanitize_resource_failure(&payload, true).expect("incognito failure redacted");
        assert_eq!(priv_info.host, "<incognito>");

        let junk = serde_json::json!({
            "resource_type": "fetch",
            "host": "example.com"
        });
        assert!(sanitize_resource_failure(&junk, false).is_none());

        let ipv6 = serde_json::json!({
            "resource_type": "script",
            "host": "[::1]:8080"
        });
        assert_eq!(
            sanitize_resource_failure(&ipv6, false).unwrap().host,
            "[::1]"
        );

        let userinfo = serde_json::json!({
            "resource_type": "script",
            "host": "user:secret@gitlab.solecode.tech/assets/app.js?tok=1"
        });
        assert_eq!(
            sanitize_resource_failure(&userinfo, false).unwrap().host,
            "gitlab.solecode.tech"
        );

        let leading_slash = serde_json::json!({
            "resource_type": "stylesheet",
            "host": "/relative/path.css"
        });
        assert!(sanitize_resource_failure(&leading_slash, false).is_none());

        let non_http = serde_json::json!({
            "resource_type": "script",
            "host": "file:///C:/Windows/win.ini"
        });
        assert!(sanitize_resource_failure(&non_http, false).is_none());

        let js_scheme = serde_json::json!({
            "resource_type": "script",
            "host": "javascript:alert(1)"
        });
        assert!(sanitize_resource_failure(&js_scheme, false).is_none());

        let non_stylesheet_link = serde_json::json!({
            "resource_type": "link",
            "host": "example.com"
        });
        assert!(sanitize_resource_failure(&non_stylesheet_link, false).is_none());
    }
}
