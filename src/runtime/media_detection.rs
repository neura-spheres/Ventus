static MEDIA_ENABLED: AtomicBool = AtomicBool::new(false);
static MEDIA_BUTTON: AtomicBool = AtomicBool::new(false);
thread_local! {
    static MEDIA_IPC_KEYS: std::cell::RefCell<HashMap<String, String>> =
        std::cell::RefCell::new(HashMap::new());
    // URI, suggested name and click time for the browser-owned download handoff.
    static MEDIA_NATIVE: std::cell::RefCell<HashMap<String, NativeMediaQueue>> =
        std::cell::RefCell::new(HashMap::new());
    static MEDIA_ASSETS: std::cell::RefCell<HashMap<String, browser::media_registry::Registry>> =
        std::cell::RefCell::new(HashMap::new());
}

struct NativeMediaIntent {
    url: String,
    stem: String,
    token: u32,
    created: Instant,
}

// WebView2 can announce two downloads out of click order. Never assign the
// second click's file name to the first response or an unrelated download.
#[derive(Default)]
struct NativeMediaQueue(std::collections::VecDeque<NativeMediaIntent>);

impl NativeMediaQueue {
    fn push(&mut self, url: String, stem: String, token: u32) {
        self.prune();
        if self.0.len() >= 16 {
            self.0.pop_front();
        }
        self.0.push_back(NativeMediaIntent {
            url,
            stem,
            token,
            created: Instant::now(),
        });
    }

    fn prune(&mut self) {
        self.0
            .retain(|intent| intent.created.elapsed() < Duration::from_secs(70));
    }

    fn take(&mut self, url: &str) -> Option<NativeMediaIntent> {
        self.prune();
        let i = self.0.iter().position(|intent| intent.url == url)?;
        self.0.remove(i)
    }
}

fn cancel_media_intent(tab: &str, token: u32) {
    MEDIA_NATIVE.with(|m| {
        if let Some(queue) = m.borrow_mut().get_mut(tab) {
            queue.0.retain(|intent| intent.token != token);
        }
    });
}

#[test]
fn native_media_intents_match_by_uri_and_expire() {
    let mut queue = NativeMediaQueue::default();
    queue.push("video".into(), "first".into(), 1);
    queue.push("audio".into(), "second".into(), 2);
    assert!(queue.take("other").is_none());
    assert_eq!(queue.take("audio").unwrap().stem, "second");
    assert_eq!(queue.take("video").unwrap().stem, "first");
    assert!(queue.take("audio").is_none());
    queue.push("old".into(), "stale".into(), 3);
    queue.0[0].created -= Duration::from_secs(71);
    assert!(queue.take("old").is_none());
}

fn media_stem(page: &str) -> String {
    let host = browser::trust::web_url(page)
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "media".into());
    let host: String = host
        .trim_start_matches("www.")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(100)
        .collect();
    format!(
        "{}_{}",
        host.trim_matches('.'),
        chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
    )
}

fn media_filename(stem: &str, name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) if ext.len() <= 10 && ext.chars().all(|c| c.is_ascii_alphanumeric()) => {
            format!("{stem}.{ext}")
        }
        _ => stem.to_owned(),
    }
}

fn media_frame_script(key: &str, hover_key: &str) -> String {
    include_str!("../ui/media-frames.js")
        .replace(
            "/* media detector */",
            include_str!("../ui/media-download.js"),
        )
        .replace("__VENTUS_MEDIA_KEY__", key)
        .replace("__VENTUS_HOVER_KEY__", hover_key)
        .replace("__VENTUS_FRAME_KEY__", &uuid::Uuid::new_v4().to_string())
}

fn media_command(key: &str, args: serde_json::Value) -> String {
    format!(
        "window.__ventusMediaBridge?.({}, ...{})",
        serde_json::json!(key),
        args
    )
}

fn configure_media(key: &str) -> String {
    media_command(
        key,
        serde_json::json!([
            "settings",
            MEDIA_ENABLED.load(Ordering::Acquire),
            MEDIA_BUTTON.load(Ordering::Acquire)
        ]),
    )
}

/// What the page says is under a right-click. Only the token matters for the download.
#[derive(serde::Serialize, serde::Deserialize)]
struct MenuMedia {
    token: u32,
    kind: MenuMediaKind,
    stream: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum MenuMediaKind {
    Image,
    Video,
    Audio,
}

/// At most a picture and the player behind it.
fn menu_media(reply: &str) -> serde_json::Value {
    let mut found: Vec<MenuMedia> = serde_json::from_str(reply).unwrap_or_default();
    found.retain(|m| m.token != 0 && m.token & browser::media_registry::NETWORK == 0);
    found.truncate(2);
    serde_json::json!(found)
}

/// A right-click menu that opens once the page says what can be downloaded there.
struct WaitingMenu {
    id: uuid::Uuid,
    tab: String,
    menu: AppEvent,
}

thread_local! {
    // One at most: a newer right-click replaces it, and whatever closes a menu clears it.
    static WAITING_MENU: std::cell::RefCell<Option<WaitingMenu>> =
        const { std::cell::RefCell::new(None) };
}

fn take_waiting_menu(id: uuid::Uuid, found: serde_json::Value) -> Option<AppEvent> {
    let mut waiting = WAITING_MENU.with(|slot| slot.borrow_mut().take_if(|w| w.id == id))?;
    if let AppEvent::ContentContextMenu { media, .. } = &mut waiting.menu {
        *media = Some(found);
    }
    Some(waiting.menu)
}

/// A page that is busy does not hold the menu back for long: whichever comes first opens it, the
/// answer or the time limit.
fn find_menu_media(
    view: &WebView,
    key: &str,
    tab: String,
    in_frame: bool,
    menu: AppEvent,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    let id = uuid::Uuid::new_v4();
    WAITING_MENU.set(Some(WaitingMenu { id, tab, menu }));
    let ask = media_command(key, serde_json::json!([0, "menu", in_frame]));
    let answer = proxy.clone();
    let asked = run_in_page(view, &ask, false, move |reply| {
        let media = menu_media(&reply);
        let _ = answer.send_event(AppEvent::MenuMedia { menu: id, media });
    });
    let wait = Duration::from_millis(if asked.is_ok() { 250 } else { 0 });
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(wait).await;
        let media = serde_json::json!([]);
        let _ = proxy.send_event(AppEvent::MenuMedia { menu: id, media });
    });
}

#[test]
fn menu_media_accepts_only_known_kinds_and_page_tokens() {
    let ok = r#"[{"token":7,"kind":"Video","stream":true}]"#;
    assert_eq!(menu_media(ok)[0]["token"], 7);
    for bad in [
        "null",
        r#"[{"token":0,"kind":"Video","stream":true}]"#,
        r#"[{"token":2147483649,"kind":"Video","stream":true}]"#,
        r#"[{"token":7,"kind":"<b>","stream":true}]"#,
    ] {
        assert_eq!(menu_media(bad), serde_json::json!([]), "{bad}");
    }
}

#[test]
fn a_waiting_menu_opens_once_and_only_for_its_own_click() {
    let wait = |tab: &str| {
        let id = uuid::Uuid::new_v4();
        let menu = AppEvent::Chrome(ChromeCommand::Reload);
        WAITING_MENU.set(Some(WaitingMenu { id, tab: tab.into(), menu }));
        id
    };
    let take = |id| take_waiting_menu(id, serde_json::json!([])).is_some();
    let first = wait("a");
    let second = wait("a");
    assert!(!take(first), "replaced by a newer right-click");
    assert!(take(second) && !take(second), "the answer and the time limit open one menu");
    let id = wait("a");
    clear_pending_context_menu_for_tab("b");
    assert!(take(id));
    let id = wait("a");
    clear_pending_context_menu_for_tab("a");
    assert!(!take(id));
    let id = wait("a");
    clear_pending_context_menu();
    assert!(!take(id));
}

#[cfg(windows)]
fn attach_media_document_handler(view: &WebView, key: String, tab: String) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2;
    use webview2_com::{
        ContentLoadingEventHandler, DOMContentLoadedEventHandler,
        WebResourceResponseReceivedEventHandler,
    };
    use wv2core::Interface;
    let Ok(core) = (unsafe { view.controller().CoreWebView2() }) else {
        return;
    };
    let Ok(webview) = core.cast::<ICoreWebView2_2>() else {
        return;
    };
    let owner = tab.clone();
    let current_key = key.clone();
    let clear = ContentLoadingEventHandler::create(Box::new(move |_, _| {
        if MEDIA_IPC_KEYS.with(|m| m.borrow().get(&owner) == Some(&current_key)) {
            MEDIA_NATIVE.with(|m| {
                m.borrow_mut().remove(&owner);
            });
            MEDIA_ASSETS.with(|m| {
                m.borrow_mut().remove(&owner);
            });
        }
        Ok(())
    }));
    let current_key = key.clone();
    let handler = DOMContentLoadedEventHandler::create(Box::new(move |sender, _| {
        if let Some(core) = sender {
            let _ = run_in_core(&core, &configure_media(&current_key), false, |_| {});
        }
        Ok(())
    }));
    // Only inspect metadata. No response bodies, cookies or authorization headers.
    let response = WebResourceResponseReceivedEventHandler::create(Box::new(move |_, args| {
        if !MEDIA_ENABLED.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(args) = args else { return Ok(()) };
        unsafe {
            let Ok(reply) = args.Response() else {
                return Ok(());
            };
            let mut status = 0;
            if reply.StatusCode(&mut status).is_err() || !matches!(status, 200 | 206) {
                return Ok(());
            }
            let Ok(headers) = reply.Headers() else {
                return Ok(());
            };
            let mime = read_pwstr(|p| headers.GetHeader(wv2core::w!("Content-Type"), p));
            let Some(kind) = browser::media_registry::kind(&mime) else {
                return Ok(());
            };
            let Ok(request) = args.Request() else {
                return Ok(());
            };
            if read_pwstr(|p| request.Method(p)) != "GET" {
                return Ok(());
            }
            let url = read_pwstr(|p| request.Uri(p));
            if url.starts_with("http")
                && MEDIA_IPC_KEYS.with(|m| m.borrow().get(&tab) == Some(&key))
            {
                MEDIA_ASSETS.with(|m| {
                    m.borrow_mut()
                        .entry(tab.clone())
                        .or_default()
                        .observe(&url, kind, || {
                            request
                                .Headers()
                                .ok()
                                .map(|h| read_pwstr(|p| h.GetHeader(wv2core::w!("Referer"), p)))
                                .unwrap_or_default()
                        })
                });
            }
        }
        Ok(())
    }));
    unsafe {
        let _ = core.add_ContentLoading(&clear, &mut Default::default());
        let _ = webview.add_DOMContentLoaded(&handler, &mut Default::default());
        let _ = webview.add_WebResourceResponseReceived(&response, &mut Default::default());
    }
}

fn sync_media_setting(
    settings: &config::DownloadSettings,
    views: &HashMap<String, WebView>,
    probe: &mut Option<tokio::task::JoinHandle<()>>,
) {
    let enabled = settings.media_detection;
    let was_enabled = MEDIA_ENABLED.swap(enabled, Ordering::AcqRel);
    let button = MEDIA_BUTTON.swap(settings.media_hover_button, Ordering::AcqRel);
    if enabled == was_enabled && button == settings.media_hover_button {
        return;
    }
    if !enabled {
        MEDIA_NATIVE.with(|m| m.borrow_mut().clear());
        MEDIA_ASSETS.with(|m| m.borrow_mut().clear());
        if let Some(job) = probe.take() {
            job.abort();
        }
    }
    for (tab_id, view) in views {
        if let Some(key) = MEDIA_IPC_KEYS.with(|m| m.borrow().get(tab_id).cloned()) {
            eval_page(view, &configure_media(&key));
        }
    }
}
