#[derive(Default)]
struct NavigationAttempt {
    first: String,
    latest: String,
    redirected: bool,
    initial_get: Option<bool>,
    error_page: bool,
}

fn attach_navigation_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
) {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2, COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
        },
        ContentLoadingEventHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler, WebResourceRequestedEventHandler,
    };
    use wv2core::PWSTR;
    use wv2win::Win32::Foundation::BOOL;

    let controller = wv.controller();
    let webview: ICoreWebView2 = unsafe {
        match controller.CoreWebView2() {
            Ok(wv) => wv,
            Err(_) => return,
        }
    };

    let navs = Arc::new(Mutex::new(HashMap::<u64, NavigationAttempt>::new()));
    let navs_start = Arc::clone(&navs);
    let proxy_start = proxy.clone();
    let tab_start = tab_id.clone();
    let start_handler = NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
        let _wd = enter_global_watchdog("com:nav_starting");
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            let mut id = 0u64;
            let _ = args.NavigationId(&mut id);
            let mut ptr = PWSTR::null();
            args.Uri(&mut ptr)?;
            let url = take_pwstr(ptr);
            if is_ubol_strictblock(&url) {
                // uBlock Origin Lite strict-blocks an ad/page by redirecting the tab to its
                // own chrome-extension://<id>/strictblock.html#<real-url>. WebView2 can't render
                // an extension page as a top-level document, so it ends as "can't reach this
                // page". Cancel it and show Ventus's own branded blocked page for the real URL.
                let real = url
                    .split_once('#')
                    .map(|(_, frag)| frag.to_string())
                    .unwrap_or_default();
                let _ = args.SetCancel(BOOL::from(true));
                tracing::info!(target: "ventus::nav", tab = %tab_start, url = %crate::utils::url::log_url(&real), "ubol strictblock redirect intercepted — showing blocked page");
                let _ = proxy_start.send_event(AppEvent::ContentStrictBlocked {
                    tab_id: tab_start.clone(),
                    url: real,
                });
                return Ok(());
            }
            if id == 0 || !is_recoverable_nav_url(&url) {
                return Ok(());
            }
            clear_pending_context_menu_for_tab(&tab_start);
            if let Ok(mut map) = navs_start.lock() {
                let attempt = map.entry(id)
                    .and_modify(|attempt| attempt.redirected = true)
                    .or_insert_with(|| NavigationAttempt {
                        first: url.clone(),
                        ..Default::default()
                    });
                attempt.latest.clone_from(&url);
            }
            tracing::info!(target: "ventus::nav", tab = %tab_start, nav_id = id, url = %crate::utils::url::log_url(&url), "NavigationStarting");
            let _ = proxy_start.send_event(AppEvent::ContentLoadStart {
                tab_id: tab_start.clone(),
                url,
                native: true,
                nav_id: id,
            });
        }
        Ok(())
    }));
    let mut start_token = Default::default();
    unsafe {
        let _ = webview.add_NavigationStarting(&start_handler, &mut start_token);
    }

    // NavigationStarting has the navigation ID but no HTTP method. Observe only document
    // requests so an interrupted form submission never becomes an automatic GET.
    let requests = Arc::clone(&navs);
    let request_handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        unsafe {
            let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            if args.ResourceContext(&mut ctx).is_ok()
                && ctx != COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT
            {
                return Ok(());
            }
            let request = args.Request()?;
            let mut dest = PWSTR::null();
            let _ = request.Headers()?.GetHeader(wv2core::w!("Sec-Fetch-Dest"), &mut dest);
            let dest = take_pwstr(dest);
            if !dest.is_empty() && dest != "document" {
                return Ok(());
            }
            let mut uri = PWSTR::null();
            request.Uri(&mut uri)?;
            let url = take_pwstr(uri);
            let mut method = PWSTR::null();
            request.Method(&mut method)?;
            let get = take_pwstr(method) == "GET";
            if let Ok(mut map) = requests.lock() {
                let unambiguous = map.len() == 1;
                for attempt in map.values_mut().filter(|a| {
                    !a.redirected && a.first.split('#').next() == url.split('#').next()
                }) {
                    // With overlapping document requests we cannot attribute a method by URL.
                    attempt.initial_get = Some(unambiguous && attempt.initial_get.is_none() && get);
                }
            }
        }
        Ok(())
    }));
    unsafe {
        if webview
            .AddWebResourceRequestedFilter(wv2core::w!("http*://*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT)
            .is_ok()
        {
            let _ = webview.add_WebResourceRequested(&request_handler, &mut Default::default());
        }
    }
    let navs_loading = Arc::clone(&navs);
    let proxy_loading = proxy.clone();
    let tab_loading = tab_id.clone();
    let loading_handler = ContentLoadingEventHandler::create(Box::new(move |_, args| {
        // A new document has no sidebar strip yet.
        let _ = proxy_loading.send_event(AppEvent::SidebarFrostReady {
            tab_id: tab_loading.clone(),
            ready: false,
        });
        let Some(args) = args else { return Ok(()) };
        unsafe {
            let mut error_page = BOOL::default();
            let _ = args.IsErrorPage(&mut error_page);
            if !error_page.as_bool() {
                return Ok(());
            }
            let mut id = 0u64;
            let _ = args.NavigationId(&mut id);
            if let Some(attempt) = navs_loading.lock().ok().as_mut().and_then(|m| m.get_mut(&id)) {
                attempt.error_page = true;
            }
        }
        Ok(())
    }));
    unsafe {
        let _ = webview.add_ContentLoading(&loading_handler, &mut Default::default());
    }
    let navs_done = Arc::clone(&navs);
    let handler = NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
        let _wd = enter_global_watchdog("com:nav_completed");
        let Some(sender) = sender else {
            return Ok(());
        };
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            let mut ok = Default::default();
            args.IsSuccess(&mut ok)?;
            let mut id = 0u64;
            let _ = args.NavigationId(&mut id);
            let Some(attempt) = navs_done
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&id))
            else {
                return Ok(());
            };
            let start_url = attempt.latest;
            let source = webview_source(&sender);
            let url = if is_recoverable_nav_url(&source) {
                source
            } else {
                start_url.clone()
            };
            if ok.as_bool() {
                if is_recoverable_nav_url(&url) {
                    tracing::info!(target: "ventus::nav", tab = %tab_id, nav_id = id, url = %crate::utils::url::log_url(&url), "NavigationCompleted OK");
                    let _ = proxy.send_event(AppEvent::ContentLoadEnd {
                        tab_id: tab_id.clone(),
                        start_url,
                        url,
                        nav_id: id,
                    });
                } else {
                    tracing::warn!(target: "ventus::nav", tab = %tab_id, nav_id = id, source = %crate::utils::url::log_url(&url), "NavigationCompleted OK but non-recoverable URL (dropped)");
                }
                return Ok(());
            }
            // Source can still point to the previous page when a request never committed.
            let url = if start_url.is_empty() { url } else { start_url };
            if !is_recoverable_nav_url(&url) {
                return Ok(());
            }
            let mut status = Default::default();
            let _ = args.WebErrorStatus(&mut status);
            if canceled_web_error_status(status.0) && !attempt.error_page {
                tracing::debug!(target: "ventus::nav", tab = %tab_id, nav_id = id, status = status.0, url = %crate::utils::url::log_url(&url), "NavigationCompleted canceled");
            } else {
                tracing::warn!(target: "ventus::nav", tab = %tab_id, nav_id = id, status = status.0, error_page = attempt.error_page, url = %crate::utils::url::log_url(&url), "NavigationCompleted FAILED");
            }
            let _ = proxy.send_event(AppEvent::ContentNavigationFailed {
                tab_id: tab_id.clone(),
                url: url.clone(),
                original_get: (attempt.initial_get == Some(true)).then_some(attempt.first),
                status: status.0,
                error_page: attempt.error_page,
                nav_id: id,
            });
            if let Some(http_url) = https_to_http(&url) {
                let event = AppEvent::HttpsUpgradeFailed {
                    tab_id: tab_id.clone(),
                    https_url: url,
                    http_url,
                };
                if canceled_web_error_status(status.0) {
                    // May be a download. DownloadNavigation clears the upgrade if so.
                    let proxy = proxy.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(ABORT_RETRY_DELAY);
                        let _ = proxy.send_event(event);
                    });
                } else {
                    let _ = proxy.send_event(event);
                }
            }
        }
        Ok(())
    }));

    let mut token = Default::default();
    unsafe {
        let _ = webview.add_NavigationCompleted(&handler, &mut token);
    }
}

#[cfg(windows)]
fn attach_csp_translate_check(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_2};
    use webview2_com::{
        NavigationCompletedEventHandler, NavigationStartingEventHandler,
        WebResourceResponseReceivedEventHandler,
    };
    use wv2core::{Interface, PWSTR};

    let controller = wv.controller();
    let webview: ICoreWebView2 = match unsafe { controller.CoreWebView2() } {
        Ok(w) => w,
        Err(_) => return,
    };
    let Ok(wv2) = webview.cast::<ICoreWebView2_2>() else {
        return;
    };

    let nav_url = Arc::new(Mutex::new(String::new()));
    let nav_url_start = Arc::clone(&nav_url);
    let checked = Arc::new(AtomicBool::new(true));
    let checked_start = Arc::clone(&checked);
    let start_handler = NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
        let _wd = enter_global_watchdog("com:nav_starting");
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            let mut ptr = PWSTR::null();
            args.Uri(&mut ptr)?;
            let url = take_pwstr(ptr);
            if let Some(key) = doc_url_key(&url) {
                if let Ok(mut current) = nav_url_start.lock() {
                    *current = key;
                }
                checked_start.store(false, Ordering::Release);
            } else {
                if let Ok(mut current) = nav_url_start.lock() {
                    current.clear();
                }
                checked_start.store(true, Ordering::Release);
            }
        }
        Ok(())
    }));
    let mut start_token = Default::default();
    unsafe {
        let _ = webview.add_NavigationStarting(&start_handler, &mut start_token);
    }

    let checked_done = Arc::clone(&checked);
    let done_handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
        checked_done.store(true, Ordering::Release);
        Ok(())
    }));
    let mut done_token = Default::default();
    unsafe {
        let _ = webview.add_NavigationCompleted(&done_handler, &mut done_token);
    }

    let nav_url_response = Arc::clone(&nav_url);
    let handler = WebResourceResponseReceivedEventHandler::create(Box::new(move |_sender, args| {
        if checked.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            let Ok(request) = args.Request() else {
                return Ok(());
            };
            let mut uptr = PWSTR::null();
            if request.Uri(&mut uptr).is_err() {
                return Ok(());
            }
            let uri = take_pwstr(uptr);
            if !(uri.starts_with("http://") || uri.starts_with("https://")) {
                return Ok(());
            }
            let Some(key) = doc_url_key(&uri) else {
                return Ok(());
            };
            let current = nav_url_response
                .lock()
                .ok()
                .map(|value| value.clone())
                .unwrap_or_default();
            if current != key {
                return Ok(());
            }
            let mut mptr = PWSTR::null();
            if request.Method(&mut mptr).is_ok() {
                let method = take_pwstr(mptr);
                if method.eq_ignore_ascii_case("OPTIONS") || method.eq_ignore_ascii_case("HEAD") {
                    return Ok(());
                }
            }
            let Ok(response) = args.Response() else {
                return Ok(());
            };
            let mut status = 0i32;
            if response.StatusCode(&mut status).is_ok()
                && matches!(status, 300..=399 | 401 | 407)
            {
                return Ok(());
            }
            checked.store(true, Ordering::Release);

            let Ok(headers) = response.Headers() else {
                return Ok(());
            };
            let name_ptr = wv2core::w!("Content-Security-Policy");
            let mut has = wv2win::Win32::Foundation::BOOL::default();
            if headers.Contains(name_ptr, &mut has).is_err() || !has.as_bool() {
                return Ok(());
            }
            let mut vptr = PWSTR::null();
            if headers.GetHeader(name_ptr, &mut vptr).is_err() {
                return Ok(());
            }
            let csp = take_pwstr(vptr);
            if app::csp_blocks_translate(&csp) {
                if let Some(host) = url::Url::parse(&uri)
                    .ok()
                    .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
                {
                    let _ = proxy.send_event(AppEvent::TranslateUnavailable {
                        host,
                        silent: true,
                        incognito: false,
                    });
                }
            }
        }
        Ok(())
    }));
    let mut token = Default::default();
    unsafe {
        let _ = wv2.add_WebResourceResponseReceived(&handler, &mut token);
    }
}

#[cfg(any(windows, test))]
fn windows_platform_version_for_build(os_build: &str) -> &'static str {
    match os_build
        .split('.')
        .next()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
    {
        26100.. => "19.0.0",
        22621.. => "15.0.0",
        22000.. => "14.0.0",
        _ => "10.0.0",
    }
}

#[cfg(any(windows, test))]
fn edge_brand_list(major: u32, version: &str, full_grease: bool) -> Vec<serde_json::Value> {
    const GREASE_CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
    const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];
    const ORDERS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let seed = major as usize;
    let grease_brand = format!(
        "Not{}A{}Brand",
        GREASE_CHARS[seed % GREASE_CHARS.len()],
        GREASE_CHARS[(seed + 1) % GREASE_CHARS.len()]
    );
    let grease_base = GREASE_VERSIONS[seed % GREASE_VERSIONS.len()];
    let grease_ver = if full_grease {
        format!("{grease_base}.0.0.0")
    } else {
        grease_base.to_string()
    };
    let order = ORDERS[seed % ORDERS.len()];
    let mut list = vec![serde_json::Value::Null; 3];
    list[order[0]] = serde_json::json!({"brand": grease_brand, "version": grease_ver});
    list[order[1]] = serde_json::json!({"brand": "Chromium", "version": version});
    list[order[2]] = serde_json::json!({"brand": "Microsoft Edge", "version": version});
    list
}

#[cfg(any(windows, test))]
fn edge_user_agent_override_params(
    full: &str,
    reduced: &str,
    major: &str,
    os_build: &str,
) -> serde_json::Value {
    let major_num = major.parse::<u32>().unwrap_or(0);
    serde_json::json!({
        "userAgent": user_agent_for(reduced),
        "userAgentMetadata": {
            "brands": edge_brand_list(major_num, major, false),
            "fullVersionList": edge_brand_list(major_num, full, true),
            "fullVersion": full,
            "platform": "Windows",
            "platformVersion": windows_platform_version_for_build(os_build),
            "architecture": if cfg!(target_arch = "aarch64") { "arm" } else { "x86" },
            "bitness": if cfg!(target_pointer_width = "64") { "64" } else { "32" },
            "model": "",
            "mobile": false,
            "wow64": false,
        }
    })
}

#[cfg(windows)]
thread_local! {
    static PENDING_IDENTITY_LOADS: std::cell::RefCell<HashMap<usize, Option<String>>> =
        std::cell::RefCell::new(HashMap::new());
}

#[cfg(windows)]
struct DeferralGuard(Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral>);

#[cfg(windows)]
impl DeferralGuard {
    fn take(
        &mut self,
    ) -> Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral> {
        self.0.take()
    }
}

#[cfg(windows)]
impl Drop for DeferralGuard {
    fn drop(&mut self) {
        if let Some(deferral) = self.0.take() {
            unsafe {
                let _ = deferral.Complete();
            }
        }
    }
}

#[cfg(windows)]
fn apply_edge_identity_then(
    core: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
    on_done: impl FnOnce() + 'static,
) {
    use std::cell::RefCell;
    use std::rc::Rc;
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;

    let Some((full, reduced, major)) = live_chromium_versions() else {
        on_done();
        return;
    };
    let os_build = utils::sysinfo::get().os_build.as_str();
    let params = edge_user_agent_override_params(&full, &reduced, &major, os_build).to_string();
    let (params, _params_wide) = pcwstr(&params);
    let slot: Rc<RefCell<Option<Box<dyn FnOnce()>>>> = Rc::new(RefCell::new(Some(Box::new(on_done))));
    let slot_cb = Rc::clone(&slot);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
        if let Err(error) = status {
            tracing::warn!(target: "ventus::nav", %error, "edge identity override failed");
        }
        if let Some(cb) = slot_cb.borrow_mut().take() {
            cb();
        }
        Ok(())
    }));
    unsafe {
        if let Err(error) = core.CallDevToolsProtocolMethod(
            wv2core::w!("Emulation.setUserAgentOverride"),
            params,
            &done,
        ) {
            tracing::warn!(target: "ventus::nav", %error, "edge identity override call failed");
            if let Some(cb) = slot.borrow_mut().take() {
                cb();
            }
        }
    }
}

#[cfg(windows)]
fn attach_edge_identity(wv: &WebView, initial_url: Option<&str>) {
    use wv2core::Interface;

    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        if let Some(url) = initial_url {
            let _ = wv.load_url(url);
        }
        return;
    };
    if live_chromium_versions().is_none() {
        if let Some(url) = initial_url {
            let _ = wv.load_url(url);
        }
        return;
    }
    let key = core.as_raw() as usize;
    PENDING_IDENTITY_LOADS.with(|m| {
        m.borrow_mut().insert(key, initial_url.map(str::to_owned));
    });
    let nav_core = core.clone();
    apply_edge_identity_then(&core, move || {
        if let Some(Some(url)) = PENDING_IDENTITY_LOADS.with(|m| m.borrow_mut().remove(&key)) {
            let (wurl, _buf) = pcwstr(&url);
            if let Err(error) = unsafe { nav_core.Navigate(wurl) } {
                tracing::warn!(target: "ventus::nav", %error, "deferred initial navigation failed");
            }
        }
    });
}

fn navigate_content_webview(wv: &WebView, url: &str) -> wry::Result<()> {
    #[cfg(windows)]
    {
        use wv2core::Interface;
        if let Ok(core) = unsafe { wv.controller().CoreWebView2() } {
            let key = core.as_raw() as usize;
            let deferred = PENDING_IDENTITY_LOADS.with(|m| {
                let mut map = m.borrow_mut();
                if let Some(slot) = map.get_mut(&key) {
                    *slot = Some(url.to_string());
                    true
                } else {
                    false
                }
            });
            if deferred {
                return Ok(());
            }
        }
    }
    wv.load_url(url)
}

fn clear_pending_identity_load(wv: &WebView) {
    #[cfg(windows)]
    {
        use wv2core::Interface;
        if let Ok(core) = unsafe { wv.controller().CoreWebView2() } {
            let key = core.as_raw() as usize;
            PENDING_IDENTITY_LOADS.with(|m| {
                m.borrow_mut().remove(&key);
            });
        }
    }
    #[cfg(not(windows))]
    let _ = wv;
}

/// Reloads the page in place the way Chrome does (CDP Page.reload, a real reload):
/// - normal (F5, Ctrl+R): the page re-checks with the server (Chrome's LOAD_VALIDATE_CACHE),
///   other files still come from the cache if they are fresh;
/// - `bypass_cache` (Ctrl+Shift+R, Shift/Ctrl+F5): the page and every file it loads skip the
///   HTTP cache and the service worker (Chrome's LOAD_BYPASS_CACHE + skip_service_worker).
/// Neither clears cookies, local storage or IndexedDB, same as Chrome.
/// Returns false when the view is not showing `url` (error page, HTTPS upgrade, ...),
/// so the caller falls back to loading the URL again.
#[cfg(windows)]
fn reload_webview(wv: &WebView, url: &str, bypass_cache: bool) -> bool {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use wv2core::PCWSTR;

    if !same_document_url(&wv.url().unwrap_or_default(), url) {
        return false;
    }
    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        return false;
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let method = wide("Page.reload");
    let params = wide(&serde_json::json!({ "ignoreCache": bypass_cache }).to_string());
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|result, _| {
        if let Err(error) = result {
            tracing::warn!(target: "ventus::nav", %error, "reload failed");
        }
        Ok(())
    }));
    unsafe {
        core.CallDevToolsProtocolMethod(PCWSTR(method.as_ptr()), PCWSTR(params.as_ptr()), &done)
            .is_ok()
    }
}

#[cfg(not(windows))]
fn reload_webview(_wv: &WebView, _url: &str, _bypass_cache: bool) -> bool {
    false
}

#[cfg(windows)]
fn edit_page_text(wv: &WebView, editor_id: &str, action: ui::events::PageTextEdit) {
    use ui::events::PageTextEdit;
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;

    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        return;
    };
    let source = unsafe { webview_source(&core) };
    let script = format!(
        "window.__neuraPrepareTextEdit?.({},{}) === true",
        serde_json::json!(editor_id),
        serde_json::json!(action),
    );
    let command = match action {
        PageTextEdit::Cut => "Cut",
        PageTextEdit::Copy => "Copy",
        PageTextEdit::Paste => "Paste",
        PageTextEdit::SelectAll => "SelectAll",
    };
    let callback_core = core.clone();
    let prepared = move |result: String| {
        if result != "true" || unsafe { webview_source(&callback_core) } != source {
            return;
        }
        let (method, _method_wide) = pcwstr("Input.dispatchKeyEvent");
        let params = serde_json::json!({"type": "rawKeyDown", "commands": [command]}).to_string();
        let (params, _params_wide) = pcwstr(&params);
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|status, _| {
            if let Err(error) = status {
                tracing::warn!(target: "ventus::context", %error, "text edit command failed");
            }
            Ok(())
        }));
        if let Err(error) = unsafe { callback_core.CallDevToolsProtocolMethod(method, params, &done) }
        {
            tracing::warn!(target: "ventus::context", %error, "text edit command failed");
        }
    };
    let _ = wv.focus();
    if let Err(error) = run_in_core(&core, &script, false, prepared) {
        tracing::warn!(target: "ventus::context", %error, "could not prepare text field");
    }
}

#[cfg(not(windows))]
fn edit_page_text(_wv: &WebView, _editor_id: &str, _action: ui::events::PageTextEdit) {}

/// Deletes what the current site stored in the browser (local storage, IndexedDB, service
/// workers, Cache Storage), then hard reloads it. Cookies stay, so the user stays signed in.
/// Fixes sites stuck on old saved state, which a reload alone never clears.
#[cfg(windows)]
fn clear_site_data(wv: &WebView, origin: &str) -> bool {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use wv2core::PCWSTR;

    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        return false;
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let method = wide("Storage.clearDataForOrigin");
    let params = wide(
        &serde_json::json!({
            "origin": origin,
            "storageTypes": "file_systems,indexeddb,local_storage,websql,service_workers,cache_storage",
        })
        .to_string(),
    );
    let reload_core = core.clone();
    // Reload only once the data is gone, or the page could save its old state again.
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
        if let Err(error) = &result {
            tracing::warn!(target: "ventus::nav", %error, "clear site data failed");
        }
        let method = wide("Page.reload");
        let params = wide(r#"{"ignoreCache":true}"#);
        let noop = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        unsafe {
            let _ = reload_core.CallDevToolsProtocolMethod(
                PCWSTR(method.as_ptr()),
                PCWSTR(params.as_ptr()),
                &noop,
            );
        }
        Ok(())
    }));
    unsafe {
        core.CallDevToolsProtocolMethod(PCWSTR(method.as_ptr()), PCWSTR(params.as_ptr()), &done)
            .is_ok()
    }
}

#[cfg(not(windows))]
fn clear_site_data(_wv: &WebView, _origin: &str) -> bool {
    false
}

fn same_document_url(a: &str, b: &str) -> bool {
    let parse = |s: &str| {
        url::Url::parse(s).ok().map(|mut u| {
            u.set_fragment(None);
            u
        })
    };
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a == b)
}

#[cfg(windows)]
fn doc_url_key(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

#[cfg(windows)]
fn attach_title_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
) {
    use webview2_com::DocumentTitleChangedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;

    let controller = wv.controller();
    let webview: ICoreWebView2 = match unsafe { controller.CoreWebView2() } {
        Ok(w) => w,
        Err(_) => return,
    };

    unsafe {
        let title = webview_title(&webview);
        if !title.trim().is_empty() {
            let _ = proxy.send_event(AppEvent::ContentTitle {
                tab_id: tab_id.clone(),
                title,
            });
        }
    }

    let handler = DocumentTitleChangedEventHandler::create(Box::new(move |sender, _args| {
        let Some(sender) = sender else {
            return Ok(());
        };
        let title = unsafe { webview_title(&sender) };
        if !title.trim().is_empty() {
            let _ = proxy.send_event(AppEvent::ContentTitle {
                tab_id: tab_id.clone(),
                title,
            });
        }
        Ok(())
    }));

    let mut token = Default::default();
    unsafe {
        let _ = webview.add_DocumentTitleChanged(&handler, &mut token);
    }
}

const PIP_BAR_HEIGHT: u32 = 32;
const PIP_DEFAULT_W: u32 = 420;
const PIP_DEFAULT_CONTENT_H: u32 = 320;
const PIP_MIN_W: u32 = 260;
const PIP_MIN_CONTENT_H: u32 = 180;
const PIP_EDGE_MARGIN: f64 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewWindowAction {
    Popup,
    Tab,
    Ignore,
}

fn is_blank_popup_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank")
}

fn classify_new_window(
    url: &str,
    sized: bool,
    show_toolbar: bool,
    incognito: bool,
) -> NewWindowAction {
    let as_tab = needs_window_handoff(url)
        || url.starts_with("http://")
        || url.starts_with("https://");
    if sized
        || !show_toolbar
        || is_auth_popup_url(url)
        || is_blank_popup_url(url)
        || (incognito && !as_tab)
    {
        NewWindowAction::Popup
    } else if as_tab {
        NewWindowAction::Tab
    } else {
        NewWindowAction::Ignore
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PipTrigger {
    Manual,
    Share,
    TabSwitch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PipHint {
    width: u32,
    height: u32,
    disallow_return_to_opener: bool,
    trigger: PipTrigger,
    origin: String,
    expires_at: std::time::Instant,
}

#[derive(Default)]
struct PipHintTracker {
    entries: HashMap<String, PipHint>,
}

impl PipHintTracker {
    const TTL: std::time::Duration = std::time::Duration::from_secs(2);

    fn record(
        &mut self,
        tab_id: String,
        width: u32,
        height: u32,
        disallow_return_to_opener: bool,
        trigger: PipTrigger,
        origin: String,
        now: std::time::Instant,
    ) {
        self.entries.retain(|_, hint| hint.expires_at > now);
        self.entries.insert(
            tab_id,
            PipHint {
                width,
                height,
                disallow_return_to_opener,
                trigger,
                origin,
                expires_at: now + Self::TTL,
            },
        );
    }

    fn take(&mut self, tab_id: &str, now: std::time::Instant) -> Option<PipHint> {
        self.entries.retain(|_, hint| hint.expires_at > now);
        self.entries.remove(tab_id)
    }
}

thread_local! {
    static PENDING_PIP_HINTS: std::cell::RefCell<PipHintTracker> =
        std::cell::RefCell::new(PipHintTracker::default());
}

fn auto_pip_returned(auto: bool, opener: &str, active: Option<&str>) -> bool {
    auto && !opener.is_empty() && active == Some(opener)
}

// WebView2 has no unified native PiP indicator. Use the popup ID for documents
// and None for the page's current video, so a late close cannot clear its successor.
thread_local! {
    static PIP_OWNERS: std::cell::RefCell<HashSet<(String, Option<u64>)>> =
        std::cell::RefCell::new(HashSet::new());
}

fn set_pip_owner(tab: &str, popup: Option<u64>, active: bool) {
    PIP_OWNERS.with(|owners| {
        let key = (tab.to_owned(), popup);
        if active {
            owners.borrow_mut().insert(key);
        } else {
            owners.borrow_mut().remove(&key);
        }
    });
}

fn view_has_pip(tab: &str) -> bool {
    PIP_OWNERS.with(|owners| owners.borrow().iter().any(|(owner, _)| owner == tab))
}

#[cfg(windows)]
fn show_window_no_activate(window: &tao::window::Window) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE},
    };
    unsafe {
        let _ = ShowWindow(HWND(window.hwnd()), SW_SHOWNOACTIVATE);
    }
}

struct AutoPipPrompt {
    id: u64,
    tab_id: String,
    origin: String,
    _bar: WebView,
    window: tao::window::Window,
}

#[cfg(windows)]
fn check_auto_pip(
    wv: &WebView,
    tab_id: String,
    generation: u64,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
) {
    let Some(origin) = wv.url().ok().and_then(|url| normalize_webview_origin(&url)) else {
        return;
    };
    if current_permission_action(&origin, "auto_pip") == "block" || view_has_pip(&tab_id) {
        return;
    }
    // The eligibility probe must never confer transient user activation.
    let _ = run_in_page(wv, "window.__neuraPrepareAutoPip?.()", false, move |reply| {
        if reply == "true" {
            let _ = proxy.send_event(AppEvent::AutoPipReady { generation, tab_id, origin });
        }
    });
}

#[cfg(windows)]
fn enter_approved_pip(wv: &WebView, origin: &str) {
    if wv.url().ok().and_then(|url| normalize_webview_origin(&url)).as_deref() != Some(origin)
        || current_permission_action(origin, "auto_pip") == "block"
    {
        return;
    }
    let origin = serde_json::to_string(origin).unwrap_or_default();
    eval_page_as_click(wv, &format!("location.origin === {origin} && window.__neuraAutoPipEnter?.()"));
}

#[cfg(windows)]
fn show_auto_pip_prompt(
    elwt: &tao::event_loop::EventLoopWindowTarget<AppEvent>,
    main: &tao::window::Window,
    ctx: &mut wry::WebContext,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    theme: WebViewTheme,
    id: u64,
    tab_id: String,
    origin: String,
    private: bool,
) -> Option<AutoPipPrompt> {
    let scale = main.scale_factor();
    let rect = pip_window_rect(320, 190, scale, monitor_work_area(main)?);
    let window = WindowBuilder::new()
        .with_title("Ventus")
        .with_inner_size(tao::dpi::LogicalSize::new(rect.w, rect.total_h))
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top(true)
        .with_visible(false)
        .build(elwt).ok()?;
    window.set_outer_position(tao::dpi::PhysicalPosition::new(rect.x, rect.y));
    set_window_corners(&window, true);
    set_window_theme(&window, theme);
    let html = ui::popup::popup_chrome_html(
        true, origin.trim_start_matches("https://"), origin.starts_with("https://"),
        false, theme_is_dark(theme), Some(private),
    );
    let size = window.inner_size();
    let bounds = Rect { x: 0, y: 0, width: size.width, height: size.height };
    let bar = popup_bar_builder(&window, bounds, ctx, proxy, id, &html, theme)
        .build()
        .ok()?;
    show_window_no_activate(&window);
    Some(AutoPipPrompt { id, tab_id, origin, _bar: bar, window })
}

#[cfg(windows)]
fn take_pip_hint(tab_id: &str) -> Option<PipHint> {
    PENDING_PIP_HINTS.with(|t| t.borrow_mut().take(tab_id, std::time::Instant::now()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PipWindowRect {
    w: u32,
    total_h: u32,
    x: i32,
    y: i32,
    max_w: u32,
    max_total_h: u32,
}

fn pip_window_rect(
    req_w: u32,
    req_h: u32,
    scale: f64,
    work_area: (i32, i32, i32, i32),
) -> PipWindowRect {
    let bar_h = PIP_BAR_HEIGHT;
    let scale = scale.max(0.5);
    let (left, top, right, bottom) = work_area;
    let work_w = ((right - left).max(1) as f64) / scale;
    let work_h = ((bottom - top).max(1) as f64) / scale;
    let max_w = ((work_w * 0.80).floor() as u32).max(PIP_MIN_W);
    let max_total_h = ((work_h * 0.80).floor() as u32).max(PIP_MIN_CONTENT_H + bar_h);
    let max_content_h = max_total_h.saturating_sub(bar_h).max(PIP_MIN_CONTENT_H);
    let w = if req_w > 0 { req_w } else { PIP_DEFAULT_W }.clamp(PIP_MIN_W, max_w);
    let content_h = if req_h > 0 {
        req_h
    } else {
        PIP_DEFAULT_CONTENT_H
    }
    .clamp(PIP_MIN_CONTENT_H, max_content_h);
    let total_h = content_h + bar_h;
    let phys_w = (w as f64 * scale).round() as i32;
    let phys_h = (total_h as f64 * scale).round() as i32;
    let margin = (PIP_EDGE_MARGIN * scale).round() as i32;
    let x = (right - phys_w - margin).max(left);
    let y = (bottom - phys_h - margin).max(top);
    PipWindowRect {
        w,
        total_h,
        x,
        y,
        max_w,
        max_total_h,
    }
}

struct LinkClickHint {
    url: String,
    foreground: bool,
    at: std::time::Instant,
}

impl LinkClickHint {
    fn disposition(self, url: &str, user_initiated: bool) -> Option<bool> {
        (user_initiated && self.url == url && self.at.elapsed() < std::time::Duration::from_millis(500))
            .then_some(self.foreground)
    }
}

type LinkHintSlot = std::rc::Rc<std::cell::Cell<Option<LinkClickHint>>>;

// A new-window request (target=_blank link, window.open, ctrl/middle click) should become a
// normal tab — NOT a bare popup OS window like WRY's default handler does. The exception is a
// real popup: OAuth sign-in, share sheets, payment dialogs, and Document PiP (`about:blank`),
// which we wrap in a Ventus-styled window (preserving window.opener via SetNewWindow).
#[cfg(windows)]
fn attach_new_window_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    incognito: bool,
    opener_tab_id: Option<String>,
    link_hint: LinkHintSlot,
) {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::ICoreWebView2, NewWindowRequestedEventHandler,
    };
    use wv2core::PWSTR;

    let controller = wv.controller();
    let webview: ICoreWebView2 = unsafe {
        match controller.CoreWebView2() {
            Ok(wv) => wv,
            Err(_) => return,
        }
    };

    let handler = NewWindowRequestedEventHandler::create(Box::new(move |_sender, args| {
        let _wd = enter_global_watchdog("com:new_window_requested");
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            let mut ptr = PWSTR::null();
            args.Uri(&mut ptr)?;
            let url = take_pwstr(ptr);

            let mut sized: wv2win::Win32::Foundation::BOOL = Default::default();
            let mut show_toolbar = wv2win::Win32::Foundation::BOOL::from(true);
            let mut win_w = 0u32;
            let mut win_h = 0u32;
            if let Ok(features) = args.WindowFeatures() {
                let _ = features.HasSize(&mut sized);
                let _ = features.ShouldDisplayToolbar(&mut show_toolbar);
                let _ = features.Width(&mut win_w);
                let _ = features.Height(&mut win_h);
            }

            // Popup / Document PiP → wrap it. We take a deferral so the request stays pending
            // while the main loop (which can create windows) builds the wrapper and hands our
            // WebView back via SetNewWindow. If anything fails, the deferral completes without
            // a new window and WebView2 falls back to its own popup (except in Incognito).
            match classify_new_window(&url, sized.as_bool(), show_toolbar.as_bool(), incognito) {
                NewWindowAction::Popup => {
                    if let Ok(deferral) = args.GetDeferral() {
                        let _ = args.SetHandled(incognito);
                        PENDING_POPUPS.with(|q| {
                            q.borrow_mut().push_back(PendingPopup {
                                args: args.clone(),
                                deferral,
                                width: win_w,
                                height: win_h,
                                incognito,
                                opener_tab_id: opener_tab_id.clone(),
                                is_blank: is_blank_popup_url(&url),
                            });
                        });
                        let _ = proxy.send_event(AppEvent::CreatePopupWindow);
                    }
                }
                NewWindowAction::Tab => {
                    if let Ok(deferral) = args.GetDeferral() {
                        let _ = args.SetHandled(incognito);
                        PENDING_TAB_HANDOFFS.with(|q| {
                            let mut gesture = Default::default();
                            let _ = args.IsUserInitiated(&mut gesture);
                            q.borrow_mut().push(PendingTabHandoff {
                                opener: opener_tab_id.clone(),
                                user_initiated: gesture.as_bool(),
                                hint: link_hint.clone(),
                                args: args.clone(),
                                deferral,
                                url: url.clone(),
                                incognito,
                            });
                        });
                        let _ = proxy.send_event(AppEvent::CreateTabFromHandoff);
                    }
                }
                NewWindowAction::Ignore => {}
            }
        }
        Ok(())
    }));

    let mut token = Default::default();
    unsafe {
        let _ = webview.add_NewWindowRequested(&handler, &mut token);
    }
}

fn is_auth_popup_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    if host == "accounts.google.com" {
        return path.starts_with("/gsi/")
            || path.starts_with("/o/oauth2/")
            || path.starts_with("/signin/oauth");
    }
    if host.ends_with(".facebook.com") && path.contains("/dialog/oauth") {
        return true;
    }
    path.starts_with("/oauth")
        || path.contains("/oauth/")
        || path.contains("oauth20_authorize")
        || path.starts_with("/authorize")
        || path.contains("/authorize/")
        || path.contains("/single_sign_on")
}

enum PopupKind {
    Standard,
    Pip {
        opener_tab_id: String,
        auto_entered: bool,
    },
}

// A wrapped popup or Document PiP window: a frameless Ventus-styled window with a slim top bar
// above the content. Fields drop in declaration order, so the WebViews (children of the window)
// are torn down before the window itself.
struct PopupWindow {
    content: WebView,
    bar: WebView,
    window: tao::window::Window,
    bar_h: u32,
    incognito: bool,
    kind: PopupKind,
    closing: bool,
    closing_on_return: bool,
    permission_origin: Option<String>,
}

impl PopupWindow {
    fn is_pip(&self) -> bool {
        matches!(self.kind, PopupKind::Pip { .. })
    }

    fn opener_tab_id(&self) -> Option<&str> {
        match &self.kind {
            PopupKind::Pip { opener_tab_id, .. } => Some(opener_tab_id.as_str()),
            PopupKind::Standard => None,
        }
    }

    fn request_pip_close(
        &mut self,
        id: u64,
        proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
        rt: &tokio::runtime::Runtime,
        opener_active: bool,
    ) {
        self.closing_on_return = opener_active;
        if self.closing { return; }
        self.closing = true;
        self.window.set_visible(false);
        // WebView2 dispatches pagehide before WindowCloseRequested. Let the site
        // reclaim its UI before releasing the controller, even for the bar's X.
        let _ = self.content.evaluate_script("window.close()");
        let proxy = proxy.clone();
        rt.spawn(async move {
            // A hung renderer must not block the next PiP indefinitely.
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = proxy.send_event(AppEvent::PopupClose { id });
        });
    }

    fn is_auto_entered(&self) -> bool {
        matches!(self.kind, PopupKind::Pip { auto_entered: true, .. })
    }

    #[cfg(windows)]
    fn sync_theme(&self, theme: WebViewTheme) {
        let _ = self.content.set_theme(theme);
        set_window_theme(&self.window, theme);
        let dark = theme_is_dark(theme);
        let _ = self
            .bar
            .evaluate_script(&format!("window.__popup&&window.__popup.setTheme({dark})"));
    }
}

#[cfg(windows)]
struct PendingPopup {
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2NewWindowRequestedEventArgs,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    width: u32,
    height: u32,
    incognito: bool,
    opener_tab_id: Option<String>,
    is_blank: bool,
}

// Queue of popups awaiting a wrapper window. The NewWindowRequested handler (a COM callback on
// the UI thread) pushes here and wakes the event loop, which drains it on the same thread — so
// the !Send COM objects never cross threads.
#[cfg(windows)]
thread_local! {
    static PENDING_POPUPS: std::cell::RefCell<std::collections::VecDeque<PendingPopup>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[cfg(windows)]
fn clear_pending_popups(only_incognito: bool) {
    let dropped: Vec<PendingPopup> = PENDING_POPUPS.with(|q| {
        let mut q = q.borrow_mut();
        if only_incognito {
            let mut keep = std::collections::VecDeque::new();
            let mut drop_list = Vec::new();
            while let Some(item) = q.pop_front() {
                if item.incognito {
                    drop_list.push(item);
                } else {
                    keep.push_back(item);
                }
            }
            *q = keep;
            drop_list
        } else {
            q.drain(..).collect()
        }
    });
    // Complete deferrals and drop COM objects outside the RefCell borrow.
    for pending in dropped {
        let _ = unsafe { pending.deferral.Complete() };
    }
}

fn needs_window_handoff(url: &str) -> bool {
    url.starts_with("blob:") || url.starts_with("data:") || url.starts_with("filesystem:")
}

#[cfg(windows)]
struct PendingTabHandoff {
    opener: Option<String>,
    user_initiated: bool,
    hint: LinkHintSlot,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2NewWindowRequestedEventArgs,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    url: String,
    incognito: bool,
}

#[cfg(windows)]
thread_local! {
    static PENDING_TAB_HANDOFFS: std::cell::RefCell<Vec<PendingTabHandoff>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(windows)]
fn handoff_new_window(
    wv: &WebView,
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2NewWindowRequestedEventArgs,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    document_pip: bool,
) -> bool {
    let core = unsafe { wv.controller().CoreWebView2() };
    let Ok(core) = core else {
        unsafe {
            let _ = deferral.Complete();
        }
        return false;
    };
    if unsafe { args.SetNewWindow(&core) }.is_err() {
        unsafe {
            let _ = deferral.Complete();
        }
        return false;
    }
    unsafe {
        let _ = args.SetHandled(true);
    }
    clear_pending_identity_load(wv);
    // A Document PiP inherits the opener's about:blank document. It makes no
    // initial network request. Complete before showing it, without waiting for CDP.
    if document_pip {
        return unsafe { deferral.Complete() }.is_ok();
    }
    apply_edge_identity_then(&core, move || unsafe {
        let _ = deferral.Complete();
    });
    true
}

#[cfg(windows)]
struct RawParentHwnd(isize);

#[cfg(windows)]
impl wry::raw_window_handle::HasWindowHandle for RawParentHwnd {
    fn window_handle(
        &self,
    ) -> Result<wry::raw_window_handle::WindowHandle<'_>, wry::raw_window_handle::HandleError> {
        let hwnd = std::num::NonZeroIsize::new(self.0)
            .ok_or(wry::raw_window_handle::HandleError::Unavailable)?;
        let handle = wry::raw_window_handle::Win32WindowHandle::new(hwnd);
        Ok(unsafe {
            wry::raw_window_handle::WindowHandle::borrow_raw(
                wry::raw_window_handle::RawWindowHandle::Win32(handle),
            )
        })
    }
}

#[cfg(windows)]
struct AbortOnDrop(Option<tokio::task::AbortHandle>);

#[cfg(windows)]
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[cfg(windows)]
struct InflightPopup {
    // Declared BEFORE `window` so child WebView2 controllers close before the parent HWND is destroyed.
    slots: PopupBuildSlots<WebView>,
    window: tao::window::Window,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2NewWindowRequestedEventArgs,
    deferral: DeferralGuard,
    bar_h: u32,
    incognito: bool,
    kind: PopupKind,
    permission_origin: Option<String>,
    started: Instant,
    window_ms: u64,
    content_ms: Option<u64>,
    bar_ms: Option<u64>,
    trust: crate::browser::trust::Shared,
    timeout_abort: AbortOnDrop,
}

#[cfg(windows)]
thread_local! {
    static INFLIGHT_POPUPS: std::cell::RefCell<HashMap<u64, InflightPopup>> =
        std::cell::RefCell::new(HashMap::new());
}

#[cfg(windows)]
fn clear_inflight_popups(only_incognito: bool) {
    let dropped: Vec<InflightPopup> = INFLIGHT_POPUPS.with(|m| {
        let mut map = m.borrow_mut();
        if only_incognito {
            let ids: Vec<u64> = map
                .iter()
                .filter(|(_, p)| p.incognito)
                .map(|(&id, _)| id)
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        } else {
            map.drain().map(|(_, p)| p).collect()
        }
    });
    // Drop Window / WebView / DeferralGuard outside the RefCell borrow.
    drop(dropped);
}

#[cfg(windows)]
const POPUP_BUILD_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(windows)]
fn timeout_inflight_popup(id: u64) {
    let timed_out = INFLIGHT_POPUPS.with(|m| {
        let mut map = m.borrow_mut();
        // If both controllers already settled, let the queued PopupWebViewReady finish it.
        if map
            .get(&id)
            .is_some_and(|p| p.slots.content.is_some() && p.slots.bar.is_some())
        {
            return None;
        }
        map.remove(&id)
    });
    if let Some(p) = timed_out {
        tracing::warn!(
            target: "ventus::perf",
            id,
            incognito = p.incognito,
            content_ready = p.slots.content.is_some(),
            bar_ready = p.slots.bar.is_some(),
            elapsed_ms = p.started.elapsed().as_millis() as u64,
            "popup WebView async creation timed out; releasing deferral to unblock opener"
        );
        drop(p);
    }
}

#[cfg(windows)]
fn start_spawn_popup_window(
    elwt: &tao::event_loop::EventLoopWindowTarget<AppEvent>,
    main_window: &tao::window::Window,
    pending: PendingPopup,
    active: Option<&str>,
    id: u64,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    web_context: &mut wry::WebContext,
    browser_args: &str,
    theme: WebViewTheme,
    trust: crate::browser::trust::Shared,
) {
    let started = Instant::now();
    let deferral = DeferralGuard(Some(pending.deferral));
    let pip_hint = if pending.is_blank {
        pending.opener_tab_id.as_deref().and_then(take_pip_hint)
    } else {
        None
    };
    let dark = theme_is_dark(theme);

    let mut permission_origin = None;
    let (window, bar_h, kind, bar_html) = if let Some(hint) = pip_hint {
        let opener_tab_id = pending.opener_tab_id.clone().unwrap_or_default();
        if auto_pip_returned(hint.trigger == PipTrigger::TabSwitch, &opener_tab_id, active) {
            let _ = unsafe { pending.args.SetHandled(true) };
            return;
        }
        if hint.trigger != PipTrigger::Manual {
            match current_permission_action(&hint.origin, "auto_pip").as_str() {
                "block" => {
                    let _ = unsafe { pending.args.SetHandled(true) };
                    return;
                }
                _ if hint.trigger == PipTrigger::TabSwitch => {}
                "allow" if !pending.incognito => {}
                _ => permission_origin = Some(hint.origin.clone()),
            }
        }
        let req_w = if hint.width > 0 { hint.width } else { pending.width };
        let req_h = if hint.height > 0 { hint.height } else { pending.height };
        let scale = main_window.scale_factor();
        let work_area = monitor_work_area(main_window).unwrap_or((0, 0, 1920, 1080));
        let rect = pip_window_rect(req_w, req_h, scale, work_area);
        let Ok(window) = WindowBuilder::new()
            .with_title("Ventus")
            .with_inner_size(LogicalSize::new(rect.w, rect.total_h))
            .with_min_inner_size(LogicalSize::new(PIP_MIN_W, PIP_MIN_CONTENT_H + PIP_BAR_HEIGHT))
            .with_max_inner_size(LogicalSize::new(rect.max_w, rect.max_total_h))
            .with_decorations(false)
            .with_resizable(true)
            .with_always_on_top(true)
            .with_visible(false)
            .with_undecorated_shadow(false)
            .build(elwt)
        else {
            return;
        };
        window.set_outer_position(tao::dpi::PhysicalPosition::new(rect.x, rect.y));
        keep_pip_frameless(&window);
        install_resize_border_subclass(&window, Arc::new(AtomicBool::new(false)), false);
        set_window_corners(&window, true);
        set_window_shadow(&window, true);
        set_window_theme(&window, theme);
        let html = ui::popup::popup_chrome_html(
            true,
            hint.origin.trim_start_matches("https://"),
            hint.origin.starts_with("https://"),
            !hint.disallow_return_to_opener,
            dark,
            permission_origin.is_some().then_some(pending.incognito),
        );
        (
            window,
            PIP_BAR_HEIGHT,
            PopupKind::Pip {
                opener_tab_id,
                auto_entered: hint.trigger == PipTrigger::TabSwitch,
            },
            html,
        )
    } else {
        let bar_h = 40u32;
        let w = if pending.width >= 200 {
            pending.width.min(1600)
        } else {
            480
        };
        let body_h = if pending.height >= 200 {
            pending.height.min(1200)
        } else {
            600
        };
        let total_h = body_h + bar_h;
        let Ok(window) = WindowBuilder::new()
            .with_title("Ventus")
            .with_inner_size(LogicalSize::new(w, total_h))
            .with_decorations(false)
            .with_resizable(false)
            .with_visible(false)
            .with_undecorated_shadow(false)
            .build(elwt)
        else {
            return;
        };
        center_popup(&window, main_window, w, total_h);
        set_window_corners(&window, false);
        set_window_theme(&window, theme);
        let html = ui::popup::popup_chrome_html(false, "", false, false, dark, None);
        (window, bar_h, PopupKind::Standard, html)
    };

    let window_ms = started.elapsed().as_millis() as u64;
    let size = window.inner_size();
    let scale = window.scale_factor();
    let bar_px = logical_to_physical(bar_h as f64, scale)
        .min(size.height.saturating_sub(1).max(1))
        .max(1);
    let bar_rect = Rect {
        x: 0,
        y: 0,
        width: size.width.max(1),
        height: bar_px,
    };
    let content_rect = Rect {
        x: 0,
        y: bar_px as i32,
        width: size.width.max(1),
        height: size.height.saturating_sub(bar_px).max(1),
    };

    let parent_hwnd = RawParentHwnd(window.hwnd() as isize);

    let is_pip = matches!(kind, PopupKind::Pip { .. });
    tracing::debug!(
        target: "ventus::perf",
        id,
        incognito = pending.incognito,
        is_pip,
        window_ms,
        "popup async WebView2 creation started"
    );

    // Register BEFORE launching async controller creation so any synchronous or re-entrant
    // completion finds `id` and never leaks the hidden window or stalls the deferral.
    INFLIGHT_POPUPS.with(|m| {
        m.borrow_mut().insert(
            id,
            InflightPopup {
                slots: PopupBuildSlots::default(),
                window,
                args: pending.args,
                deferral,
                bar_h,
                incognito: pending.incognito,
                kind,
                permission_origin,
                started,
                window_ms,
                content_ms: None,
                bar_ms: None,
                trust,
                timeout_abort: AbortOnDrop(None),
            },
        );
    });

    let start_res = build_popup_content_webview_async(
        &parent_hwnd,
        content_rect,
        web_context,
        browser_args,
        theme,
        id,
        proxy.clone(),
    )
    .map_err(|e| ("content", e))
    .and_then(|()| {
        build_popup_bar_webview_async(
            &parent_hwnd,
            bar_rect,
            web_context,
            proxy.clone(),
            id,
            &bar_html,
            theme,
        )
        .map_err(|e| ("bar", e))
    });
    if let Err((part, error)) = start_res {
        tracing::warn!(
            target: "ventus::perf",
            id,
            part,
            %error,
            "popup async WebView2 creation failed to start"
        );
        let removed = INFLIGHT_POPUPS.with(|m| m.borrow_mut().remove(&id));
        drop(removed);
        return;
    }
    INFLIGHT_POPUPS.with(|m| {
        if let Some(slot) = m.borrow_mut().get_mut(&id) {
            let proxy_timeout = proxy;
            let handle = rt.spawn(async move {
                tokio::time::sleep(POPUP_BUILD_TIMEOUT).await;
                let _ = proxy_timeout.send_event(AppEvent::PopupBuildTimeout { id });
            });
            slot.timeout_abort.0 = Some(handle.abort_handle());
        }
    });
}

#[cfg(windows)]
fn finalize_popup_window(
    id: u64,
    active: Option<&str>,
    has_incognito: bool,
    opener_alive: impl Fn(&str) -> bool,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
) -> Option<PopupWindow> {
    let mut inflight = INFLIGHT_POPUPS.with(|m| m.borrow_mut().remove(&id))?;
    let finalize_start = Instant::now();
    if inflight.incognito && !has_incognito {
        return None;
    }
    if let PopupKind::Pip {
        ref opener_tab_id,
        auto_entered,
    } = inflight.kind
    {
        if !opener_alive(opener_tab_id) || auto_pip_returned(auto_entered, opener_tab_id, active) {
            let _ = unsafe { inflight.args.SetHandled(true) };
            return None;
        }
    }
    let (content, bar) = match inflight.slots.take_ready() {
        Ok(pair) => pair,
        Err(err) => {
            tracing::warn!(target: "ventus::perf", id, error = %err, "popup WebView async creation failed");
            return None;
        }
    };

    // SetNewWindow is the last fallible step: if it succeeds we keep everything, and if it
    // fails both WebViews drop and DeferralGuard completes → default popup.
    let is_pip = matches!(inflight.kind, PopupKind::Pip { .. });
    if !handoff_new_window(&content, &inflight.args, inflight.deferral.take()?, is_pip) {
        return None;
    }

    if inflight.incognito {
        crate::utils::log_buffer::mark_private_tab(&format!("popup:{id}"));
    }
    attach_popup_content_handlers(&content, id, proxy, inflight.incognito, inflight.trust);

    let finalize_ms = finalize_start.elapsed().as_millis() as u64;
    let total_ms = inflight.started.elapsed().as_millis() as u64;
    let content_ms = inflight.content_ms.unwrap_or(0);
    let bar_ms = inflight.bar_ms.unwrap_or(0);
    if total_ms >= 1000 {
        tracing::warn!(
            target: "ventus::perf",
            id,
            window_ms = inflight.window_ms,
            content_ms,
            bar_ms,
            finalize_ms,
            total_ms,
            "popup window built asynchronously (slow Chromium controller init; UI stayed responsive)"
        );
    } else {
        tracing::debug!(
            target: "ventus::perf",
            id,
            window_ms = inflight.window_ms,
            content_ms,
            bar_ms,
            finalize_ms,
            total_ms,
            "popup window built asynchronously"
        );
    }

    Some(PopupWindow {
        content,
        bar,
        window: inflight.window,
        bar_h: inflight.bar_h,
        incognito: inflight.incognito,
        kind: inflight.kind,
        closing: false,
        closing_on_return: false,
        permission_origin: inflight.permission_origin,
    })
}

#[cfg(windows)]
fn complete_inflight_popup_part(
    id: u64,
    is_content: bool,
    res: wry::Result<WebView>,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
) {
    let _wd = enter_global_watchdog(if is_content {
        "com:popup_content_ready"
    } else {
        "com:popup_bar_ready"
    });
    let part = if is_content { "content" } else { "bar" };
    let mapped = res.map_err(|e| e.to_string());
    let err_msg = mapped.as_ref().err().cloned();
    let (ready, elapsed_ms) = INFLIGHT_POPUPS.with(|m| {
        if let Some(slot) = m.borrow_mut().get_mut(&id) {
            let elapsed = slot.started.elapsed().as_millis() as u64;
            let done = if is_content {
                slot.content_ms = Some(elapsed);
                slot.slots.set_content(mapped)
            } else {
                slot.bar_ms = Some(elapsed);
                slot.slots.set_bar(mapped)
            };
            (done, Some(elapsed))
        } else {
            (false, None)
        }
    });
    if let Some(error) = err_msg {
        tracing::warn!(
            target: "ventus::perf",
            id,
            part,
            ready,
            elapsed_ms = elapsed_ms.unwrap_or(0),
            %error,
            "popup async WebView2 controller failed"
        );
    } else {
        tracing::debug!(
            target: "ventus::perf",
            id,
            part,
            ready,
            elapsed_ms = elapsed_ms.unwrap_or(0),
            "popup async WebView2 controller settled"
        );
    }
    if ready {
        let _ = proxy.send_event(AppEvent::PopupWebViewReady { id });
    }
}

#[cfg(windows)]
fn build_popup_content_webview_async(
    window: &impl wry::raw_window_handle::HasWindowHandle,
    rect: Rect,
    web_context: &mut wry::WebContext,
    browser_args: &str,
    theme: WebViewTheme,
    id: u64,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
) -> wry::Result<()> {
    // No URL and no init script: WebView2 navigates this WebView to the popup target itself
    // once it is handed over via SetNewWindow. Same WebContext + browser args as the opener so
    // the new-window handoff is accepted.
    let bg = content_bg_for_theme(theme);
    WebViewBuilder::new_as_child(window)
        .with_bounds(rect)
        .with_background_color(bg)
        .with_incognito(false)
        .with_browser_accelerator_keys(false)
        .with_theme(theme)
        .with_additional_browser_args(browser_args.to_string())
        .with_web_context(web_context)
        .build_as_child_async(move |res| complete_inflight_popup_part(id, true, res, &proxy))
}

#[cfg(windows)]
fn popup_bar_builder<'a, W: wry::raw_window_handle::HasWindowHandle>(
    window: &'a W,
    rect: Rect,
    web_context: &'a mut wry::WebContext,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    id: u64,
    html: &str,
    theme: WebViewTheme,
) -> WebViewBuilder<'a> {
    let bg = if theme_is_dark(theme) {
        (12, 10, 9, 255)
    } else {
        (244, 242, 240, 255)
    };
    WebViewBuilder::new_as_child(window)
        .with_bounds(rect)
        .with_background_color(bg)
        .with_html(html)
        .with_browser_accelerator_keys(false)
        .with_ipc_handler(move |req: wry::http::Request<String>| {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(req.body()) else {
                return;
            };
            match v.get("cmd").and_then(|c| c.as_str()) {
                Some(choice @ ("once" | "allow" | "block")) => {
                    let _ = proxy.send_event(AppEvent::PipPermission {
                        id,
                        choice: choice.into(),
                    });
                }
                Some("popup_close") => {
                    let _ = proxy.send_event(AppEvent::PopupDismiss { id });
                }
                Some("popup_drag") => {
                    let _ = proxy.send_event(AppEvent::PopupDrag { id });
                }
                Some("popup_return_to_tab") => {
                    let _ = proxy.send_event(AppEvent::PopupReturnToTab { id });
                }
                _ => {}
            }
        })
        .with_web_context(web_context)
}

#[cfg(windows)]
fn build_popup_bar_webview_async(
    window: &impl wry::raw_window_handle::HasWindowHandle,
    rect: Rect,
    web_context: &mut wry::WebContext,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    id: u64,
    html: &str,
    theme: WebViewTheme,
) -> wry::Result<()> {
    popup_bar_builder(window, rect, web_context, proxy.clone(), id, html, theme)
        .build_as_child_async(move |res| complete_inflight_popup_part(id, false, res, &proxy))
}

#[cfg(windows)]
fn attach_popup_content_handlers(
    content: &WebView,
    id: u64,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    incognito: bool,
    trust: crate::browser::trust::Shared,
) {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::ICoreWebView2, SourceChangedEventHandler,
        WindowCloseRequestedEventHandler,
    };

    let webview: ICoreWebView2 = unsafe {
        match content.controller().CoreWebView2() {
            Ok(w) => w,
            Err(_) => return,
        }
    };

    let proxy_src = proxy.clone();
    let src = SourceChangedEventHandler::create(Box::new(move |sender, _args| {
        if let Some(sender) = sender {
            let url = unsafe { webview_source(&sender) };
            if !url.starts_with("chrome-error:")
                && !url.starts_with("chrome://")
                && !url.starts_with("edge://")
            {
                let _ = proxy_src.send_event(AppEvent::PopupUrlChanged { id, url });
            }
        }
        Ok(())
    }));
    let mut t = Default::default();
    unsafe {
        let _ = webview.add_SourceChanged(&src, &mut t);
    }

    let proxy_close = proxy.clone();
    let close = WindowCloseRequestedEventHandler::create(Box::new(move |_s, _a| {
        let _ = proxy_close.send_event(AppEvent::PopupClose { id });
        Ok(())
    }));
    let mut t2 = Default::default();
    unsafe {
        let _ = webview.add_WindowCloseRequested(&close, &mut t2);
    }

    attach_trust_handlers(content, trust.clone(), proxy.clone(), incognito, None);
    attach_download_handler(content, proxy.clone(), format!("popup:{id}"), (!incognito).then_some(trust));
    // Nested new windows from inside the popup follow the same tab/popup rules.
    attach_new_window_handler(content, proxy, incognito, None, Default::default());
}

#[cfg(windows)]
fn attach_window_close_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
) {
    use webview2_com::WindowCloseRequestedEventHandler;

    let Ok(webview) = (unsafe { wv.controller().CoreWebView2() }) else {
        return;
    };
    let handler = WindowCloseRequestedEventHandler::create(Box::new(move |_sender, _args| {
        let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::CloseTab {
            id: tab_id.clone(),
        }));
        Ok(())
    }));
    let mut token = Default::default();
    unsafe {
        let _ = webview.add_WindowCloseRequested(&handler, &mut token);
    }
}

#[cfg(windows)]
fn center_popup(popup: &tao::window::Window, main: &tao::window::Window, w: u32, h: u32) {
    let Ok(main_pos) = main.outer_position() else {
        return;
    };
    let main_size = main.outer_size();
    let scale = main.scale_factor();
    let pw = logical_to_physical(w as f64, scale) as i32;
    let ph = logical_to_physical(h as f64, scale) as i32;
    let x = main_pos.x + (main_size.width as i32 - pw) / 2;
    let y = main_pos.y + (main_size.height as i32 - ph) / 2;
    popup.set_outer_position(tao::dpi::PhysicalPosition::new(x.max(0), y.max(0)));
}

fn layout_popup(p: &PopupWindow) {
    let size = p.window.inner_size();
    let scale = p.window.scale_factor();
    let bar_px = logical_to_physical(p.bar_h as f64, scale)
        .min(size.height.saturating_sub(1).max(1))
        .max(1);
    set_content_bounds(
        &p.bar,
        Rect {
            x: 0,
            y: 0,
            width: size.width.max(1),
            height: if p.permission_origin.is_some() { size.height } else { bar_px },
        },
    );
    #[cfg(windows)]
    if p.permission_origin.is_some() {
        if let Some(hwnd) = webview_hwnd(&p.bar) {
            bring_hwnd_to_top(hwnd);
        }
    }
    set_content_bounds(
        &p.content,
        Rect {
            x: 0,
            y: bar_px as i32,
            width: size.width.max(1),
            height: size.height.saturating_sub(bar_px).max(1),
        },
    );
}

fn popup_origin(url: &str) -> (String, bool) {
    match url::Url::parse(url) {
        Ok(u) => (
            u.host_str().unwrap_or_default().to_string(),
            u.scheme() == "https",
        ),
        Err(_) => (String::new(), false),
    }
}

#[cfg(windows)]
unsafe fn webview_source(
    webview: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
) -> String {
    let mut ptr = wv2core::PWSTR::null();
    if webview.Source(&mut ptr).is_err() {
        return String::new();
    }
    take_pwstr(ptr)
}

#[cfg(windows)]
unsafe fn webview_title(
    webview: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
) -> String {
    let mut ptr = wv2core::PWSTR::null();
    if webview.DocumentTitle(&mut ptr).is_err() {
        return String::new();
    }
    take_pwstr(ptr)
}

fn is_recoverable_nav_url(url: &str) -> bool {
    ["http://", "https://", "file://", "blob:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

fn is_ubol_strictblock(url: &str) -> bool {
    url.starts_with("chrome-extension://") && url.contains("/strictblock.html")
}

fn canceled_web_error_status(status: i32) -> bool {
    matches!(status, 0 | 9 | 14)
}

#[cfg(windows)]
unsafe fn take_pwstr(ptr: wv2core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = ptr.to_string().unwrap_or_default();
    windows::Win32::System::Com::CoTaskMemFree(Some(ptr.0 as *const _));
    s
}

fn https_to_http(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    parsed.set_scheme("http").ok()?;
    Some(parsed.to_string())
}

/// The content script zooms for unclaimed keys, but never sees keys typed inside a frame or on
/// a page it does not run on (PDF viewer), so Ventus zooms those itself.
// shortcut: a frame's own app cannot claim zoom keys; needs a bridge into frames.
#[cfg(windows)]
unsafe fn zoom_if_page_cannot(
    core: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
    code: usize,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
) -> windows::core::Result<()> {
    let script = "(()=>{let a=document.activeElement;\
         while(a?.shadowRoot?.activeElement)a=a.shadowRoot.activeElement;\
         return !window.__neuraContentBridgeInstalled\
         ||/^(IFRAME|FRAME|EMBED|OBJECT)$/.test(a?.tagName)})()";
    run_in_core(core, script, false, move |result| {
        if result != "false" {
            let _ = proxy.send_event(AppEvent::Shortcut { code: code as u32 });
        }
    })
}

#[cfg(windows)]
fn attach_accelerators(wv: &WebView, proxy: tao::event_loop::EventLoopProxy<AppEvent>) {
    use webview2_com::{
        AcceleratorKeyPressedEventHandler,
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
            COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
        },
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};

    let controller = wv.controller();
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |sender, args| {
        let Some(args) = args else {
            return Ok(());
        };

        unsafe {
            let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
            args.KeyEventKind(&mut kind)?;
            if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
            {
                return Ok(());
            }

            let mut vk = 0;
            args.VirtualKey(&mut vk)?;
            let mut lparam = 0;
            args.KeyEventLParam(&mut lparam)?;
            let repeat = (lparam as u32 & (1 << 30)) != 0;
            let mut mods = 0;
            if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
                mods |= MOD_CTRL;
            }
            if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
                mods |= MOD_SHIFT;
            }
            if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 {
                mods |= MOD_ALT;
            }
            let code = msg_shortcut(vk, mods, repeat);
            if matches!(code, SC_ZOOM_IN | SC_ZOOM_OUT | SC_ZOOM_RESET) {
                // Left unhandled so the page can claim it, as in other browsers.
                if let Some(sender) = sender {
                    zoom_if_page_cannot(&sender.CoreWebView2()?, code, proxy.clone())?;
                }
            } else if code != SC_NONE {
                args.SetHandled(true)?;
                let _ = proxy.send_event(AppEvent::Shortcut { code: code as u32 });
            }
        }

        Ok(())
    }));
    let mut token = Default::default();
    unsafe {
        let _ = controller.add_AcceleratorKeyPressed(&handler, &mut token);
    }
}

const BLUR_CAPTURE_STALE_MS: u64 = 4_000;
const BLUR_MAX_DIM: u32 = 480;
const BLUR_JPEG_QUALITY: u8 = 72;

static BLUR_CAPTURE_GATE: Mutex<BlurCaptureGate> = Mutex::new(BlurCaptureGate::new());

fn dispatch_blur_capture(
    state: &AppState,
    content_views: &HashMap<String, WebView>,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) -> bool {
    if let Some(id) = &state.tab_manager.active_tab_id {
        if let Some(wv) = content_views.get(id) {
            capture_content_blur(wv, proxy.clone(), rt, false);
            return true;
        }
        if state.glass_active
            && !state.chrome_overlay_open
            && state
                .tab_manager
                .active_tab()
                .is_some_and(|t| t.is_neura_page())
        {
            capture_content_blur(chrome, proxy.clone(), rt, true);
            return true;
        }
    }
    false
}

fn capture_content_blur(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    from_chrome: bool,
) {
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_JPEG,
        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
    };
    use wv2win::Win32::Foundation::HGLOBAL;
    use wv2win::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use wv2win::Win32::System::Com::{IStream, STREAM_SEEK_END, STREAM_SEEK_SET};

    let Some(seq) = BLUR_CAPTURE_GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .try_begin(BLUR_CAPTURE_STALE_MS)
    else {
        return;
    };

    let format = if from_chrome {
        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG
    } else {
        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_JPEG
    };

    let send_empty = move |p: &tao::event_loop::EventLoopProxy<AppEvent>| {
        let _ = p.send_event(AppEvent::ContentBlurReady {
            data_url: String::new(),
            from_chrome,
            seq,
            more_pending: false,
        });
    };

    let webview: ICoreWebView2 = match unsafe { wv.controller().CoreWebView2() } {
        Ok(w) => w,
        Err(_) => {
            send_empty(&proxy);
            return;
        }
    };

    let stream: IStream =
        match unsafe { CreateStreamOnHGlobal(HGLOBAL(std::ptr::null_mut()), true) } {
            Ok(s) => s,
            Err(_) => {
                send_empty(&proxy);
                return;
            }
        };
    let read_stream = stream.clone();
    let handler_proxy = proxy.clone();
    let rt_handle = rt.handle().clone();
    let started = Instant::now();

    let handler = CapturePreviewCompletedHandler::create(Box::new(move |err| {
        let _wd = enter_global_watchdog("com:capture_blur_cb");
        let current = BLUR_CAPTURE_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_current(seq);
        if err.is_err() || !current {
            send_empty(&handler_proxy);
            return Ok(());
        }
        let stream_start = Instant::now();
        let bytes = unsafe {
            let mut len: u64 = 0;
            if read_stream
                .Seek(0, STREAM_SEEK_END, Some(&mut len))
                .is_err()
            {
                send_empty(&handler_proxy);
                return Ok(());
            }
            if read_stream.Seek(0, STREAM_SEEK_SET, None).is_err() {
                send_empty(&handler_proxy);
                return Ok(());
            }
            let mut buf = vec![0u8; len as usize];
            let mut total = 0usize;
            while total < buf.len() {
                let mut read = 0u32;
                let hr = read_stream.Read(
                    buf.as_mut_ptr().add(total) as *mut _,
                    (buf.len() - total) as u32,
                    Some(&mut read),
                );
                if hr.is_err() || read == 0 {
                    break;
                }
                total += read as usize;
            }
            buf.truncate(total);
            buf
        };
        let stream_ms = stream_start.elapsed().as_millis() as u64;
        let raw_bytes = bytes.len();
        if bytes.is_empty() {
            send_empty(&handler_proxy);
            return Ok(());
        }
        // Offload downscale + re-encode + Base64 off the COM UI thread.
        let worker_proxy = handler_proxy.clone();
        rt_handle.spawn_blocking(move || {
            let current = BLUR_CAPTURE_GATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_current(seq);
            if !current {
                let _ = worker_proxy.send_event(AppEvent::ContentBlurReady {
                    data_url: String::new(),
                    from_chrome,
                    seq,
                    more_pending: false,
                });
                return;
            }
            let enc_start = Instant::now();
            let encoded = encode_blur_backdrop_bytes(bytes, from_chrome);
            let encode_ms = enc_start.elapsed().as_millis() as u64;
            let total_ms = started.elapsed().as_millis() as u64;
            let (data_url, out_bytes) = encoded.unwrap_or_else(|| (String::new(), 0));
            if stream_ms + encode_ms >= 350 {
                tracing::warn!(
                    target: "ventus::perf",
                    seq,
                    from_chrome,
                    raw_bytes,
                    out_bytes,
                    stream_ms,
                    encode_ms,
                    total_ms,
                    "glass blur capture processing slow"
                );
            } else {
                tracing::debug!(
                    target: "ventus::perf",
                    seq,
                    from_chrome,
                    raw_bytes,
                    out_bytes,
                    stream_ms,
                    encode_ms,
                    total_ms,
                    "glass blur capture processed"
                );
            }
            let _ = worker_proxy.send_event(AppEvent::ContentBlurReady {
                data_url,
                from_chrome,
                seq,
                more_pending: false,
            });
        });
        Ok(())
    }));

    if unsafe { webview.CapturePreview(format, &stream, &handler) }.is_err() {
        send_empty(&proxy);
    }
}

struct BlurCaptureGate {
    seq: u64,
    active: Option<(u64, Instant)>,
    retry: bool,
}

impl BlurCaptureGate {
    const fn new() -> Self {
        Self {
            seq: 0,
            active: None,
            retry: false,
        }
    }

    fn try_begin(&mut self, stale_ms: u64) -> Option<u64> {
        if let Some((_, started)) = self.active {
            if started.elapsed().as_millis() < stale_ms as u128 {
                self.retry = true;
                return None;
            }
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        self.active = Some((self.seq, Instant::now()));
        self.retry = false;
        Some(self.seq)
    }

    fn is_current(&self, seq: u64) -> bool {
        seq != 0 && self.seq == seq
    }

    fn finish(&mut self, seq: u64) -> bool {
        if self.active.is_some_and(|(active_seq, _)| active_seq == seq) {
            self.active = None;
            std::mem::take(&mut self.retry)
        } else {
            false
        }
    }

    fn in_flight_count(&self, stale_ms: u64) -> usize {
        usize::from(
            self.active
                .is_some_and(|(_, started)| started.elapsed().as_millis() < stale_ms as u128),
        )
    }
}

fn encode_blur_backdrop_bytes(bytes: Vec<u8>, from_chrome: bool) -> Option<(String, usize)> {
    use base64::Engine;
    if bytes.is_empty() {
        return None;
    }
    let mime = if from_chrome { "image/png" } else { "image/jpeg" };
    let out_bytes = image::load_from_memory(&bytes)
        .ok()
        .filter(|d| d.width() > BLUR_MAX_DIM || d.height() > BLUR_MAX_DIM)
        .and_then(|decoded| {
            let resized = decoded.resize(
                BLUR_MAX_DIM,
                BLUR_MAX_DIM,
                image::imageops::FilterType::Triangle,
            );
            let mut buf = Vec::new();
            let ok = if from_chrome {
                resized
                    .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
                    .is_ok()
            } else {
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, BLUR_JPEG_QUALITY)
                    .encode_image(&resized.to_rgb8())
                    .is_ok()
            };
            (ok && !buf.is_empty()).then_some(buf)
        })
        .unwrap_or(bytes);
    let len = out_bytes.len();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&out_bytes);
    Some((format!("data:{mime};base64,{encoded}"), len))
}

struct PopupBuildSlots<W> {
    content: Option<Result<W, String>>,
    bar: Option<Result<W, String>>,
}

impl<W> Default for PopupBuildSlots<W> {
    fn default() -> Self {
        Self {
            content: None,
            bar: None,
        }
    }
}

impl<W> PopupBuildSlots<W> {
    fn set_content(&mut self, res: Result<W, String>) -> bool {
        let failed = res.is_err();
        let other_failed = self.bar.as_ref().is_some_and(Result::is_err);
        self.content = Some(res);
        !other_failed && (failed || self.bar.is_some())
    }

    fn set_bar(&mut self, res: Result<W, String>) -> bool {
        let failed = res.is_err();
        let other_failed = self.content.as_ref().is_some_and(Result::is_err);
        self.bar = Some(res);
        !other_failed && (failed || self.content.is_some())
    }

    fn take_ready(self) -> Result<(W, W), String> {
        if let Some(Err(e)) = self.content {
            return Err(e);
        }
        if let Some(Err(e)) = self.bar {
            return Err(e);
        }
        let content = self
            .content
            .ok_or_else(|| "popup content controller missing".to_string())??;
        let bar = self
            .bar
            .ok_or_else(|| "popup bar controller missing".to_string())??;
        Ok((content, bar))
    }
}

#[cfg(test)]
mod pip_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn blank_popups_route_to_popup_and_links_to_tab() {
        assert_eq!(
            classify_new_window("about:blank", false, true, false),
            NewWindowAction::Popup
        );
        assert_eq!(
            classify_new_window("", false, true, false),
            NewWindowAction::Popup
        );
        assert_eq!(
            classify_new_window("https://example.com/", false, true, false),
            NewWindowAction::Tab
        );
        assert_eq!(
            classify_new_window("https://accounts.google.com/o/oauth2/v2/auth", false, true, false),
            NewWindowAction::Popup
        );
        assert_eq!(
            classify_new_window("https://example.com/", true, true, false),
            NewWindowAction::Popup
        );
    }

    #[test]
    fn link_hints_require_a_recent_matching_native_gesture() {
        let url = "https://example.org/";
        let hint = || LinkClickHint { url: url.into(), foreground: false, at: std::time::Instant::now() };
        assert_eq!(hint().disposition(url, true), Some(false));
        assert_eq!(hint().disposition(url, false), None);
        assert_eq!(hint().disposition("https://other.example/", true), None);
        let mut stale = hint();
        stale.at -= std::time::Duration::from_secs(1);
        assert_eq!(stale.disposition(url, true), None);
    }

    #[test]
    fn pip_hint_matches_tab_once_and_expires() {
        let mut tracker = PipHintTracker::default();
        let t0 = Instant::now();
        tracker.record(
            "tab-1".into(),
            400,
            300,
            true,
            PipTrigger::TabSwitch,
            "https://meet.google.com".into(),
            t0,
        );
        assert!(tracker.take("tab-2", t0).is_none());
        let got = tracker.take("tab-1", t0 + Duration::from_millis(500)).unwrap();
        assert_eq!((got.width, got.height, got.disallow_return_to_opener), (400, 300, true));
        assert_eq!(got.trigger, PipTrigger::TabSwitch);
        assert_eq!(got.origin, "https://meet.google.com");
        assert!(tracker.take("tab-1", t0 + Duration::from_millis(600)).is_none());

        tracker.record(
            "tab-1".into(),
            320,
            240,
            false,
            PipTrigger::Manual,
            "https://meet.google.com".into(),
            t0,
        );
        assert!(tracker.take("tab-1", t0 + Duration::from_secs(3)).is_none());
    }

    #[test]
    fn auto_pip_exit_and_stale_race_rules_match_chromium() {
        assert!(auto_pip_returned(true, "meet", Some("meet")));
        assert!(!auto_pip_returned(true, "meet", Some("jira")));
        assert!(!auto_pip_returned(false, "meet", Some("meet")));
        assert!(!auto_pip_returned(true, "meet", None));
    }

    #[test]
    fn pip_window_rect_clamps_and_places_bottom_right_of_work_area() {
        let r = pip_window_rect(380, 260, 1.0, (0, 0, 1920, 1040));
        assert_eq!((r.w, r.total_h), (380, 292));
        assert_eq!((r.x, r.y), (1920 - 380 - 20, 1040 - 292 - 20));

        let tiny = pip_window_rect(50, 50, 1.25, (100, 50, 1100, 750));
        assert_eq!((tiny.w, tiny.total_h), (PIP_MIN_W, PIP_MIN_CONTENT_H + PIP_BAR_HEIGHT));
        assert!(tiny.x >= 100 && tiny.y >= 50);

        let huge = pip_window_rect(5000, 5000, 1.0, (0, 0, 1000, 800));
        assert_eq!((huge.w, huge.total_h), (800, 640));
    }

    #[test]
    fn blur_capture_gate_coalesces_concurrent_requests_and_rejects_stale_results() {
        let mut gate = BlurCaptureGate::new();
        assert_eq!(gate.in_flight_count(4_000), 0);
        let seq1 = gate.try_begin(4_000).expect("first capture starts");
        assert_eq!(seq1, 1);
        assert_eq!(gate.in_flight_count(4_000), 1);
        assert!(gate.is_current(seq1));

        // Concurrent request must coalesce, never launch an overlapping capture.
        assert_eq!(gate.try_begin(4_000), None);
        assert_eq!(gate.in_flight_count(4_000), 1);

        // Finishing current request clears in-flight and signals a coalesced retry.
        assert!(gate.finish(seq1));
        assert_eq!(gate.in_flight_count(4_000), 0);

        let seq2 = gate.try_begin(4_000).expect("retry capture starts");
        assert_eq!(seq2, 2);
        // Simulate stale timeout: in_flight_count respects stale_ms and seq3 supersedes seq2.
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(gate.in_flight_count(5), 0);
        let seq3 = gate.try_begin(5).expect("stale capture superseded");
        assert_eq!(seq3, 3);
        assert!(!gate.is_current(seq2));
        assert!(gate.is_current(seq3));
        // Finishing stale seq2 must NOT clear active seq3.
        assert!(!gate.finish(seq2));
        assert_eq!(gate.in_flight_count(4_000), 1);
        assert!(!gate.finish(seq3));
        assert_eq!(gate.in_flight_count(4_000), 0);
    }

    #[test]
    fn popup_build_slots_require_both_controllers_and_fast_fail_on_error() {
        let mut a = PopupBuildSlots::<&str>::default();
        assert!(a.content.is_none() && a.bar.is_none());
        assert!(!a.set_content(Ok("content_wv")));
        assert!(a.content.is_some() && a.bar.is_none());
        assert!(a.set_bar(Ok("bar_wv")));
        assert!(a.content.is_some() && a.bar.is_some());
        assert_eq!(a.take_ready(), Ok(("content_wv", "bar_wv")));

        // Fast-fail on first error without waiting for the second controller, and do not
        // dispatch a duplicate ready signal if the second controller also errors later.
        let mut b = PopupBuildSlots::<&str>::default();
        assert!(b.set_content(Err("content boom".into())));
        assert!(!b.set_bar(Err("bar boom".into())));
        assert_eq!(b.take_ready(), Err("content boom".into()));

        // Error on second controller after first succeeded still surfaces cleanly.
        let mut c = PopupBuildSlots::<&str>::default();
        assert!(!c.set_content(Ok("content_wv")));
        assert!(c.set_bar(Err("bar boom".into())));
        assert_eq!(c.take_ready(), Err("bar boom".into()));
    }

    #[test]
    fn encode_blur_backdrop_downscales_large_images_and_preserves_format() {
        use base64::Engine;
        let img = image::RgbaImage::from_fn(1600, 900, |x, y| {
            image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 220])
        });
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let (png_url, png_out_bytes) =
            encode_blur_backdrop_bytes(png_bytes.clone(), true).expect("png encoded");
        assert!(png_url.starts_with("data:image/png;base64,"));
        let decoded_png_raw = base64::engine::general_purpose::STANDARD
            .decode(png_url.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        assert_eq!(decoded_png_raw.len(), png_out_bytes);
        let decoded_png = image::load_from_memory(&decoded_png_raw).unwrap();
        assert_eq!((decoded_png.width(), decoded_png.height()), (480, 270));

        let mut jpg_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut jpg_bytes), image::ImageFormat::Jpeg)
            .unwrap();
        let (jpg_url, jpg_out_bytes) =
            encode_blur_backdrop_bytes(jpg_bytes, false).expect("jpeg encoded");
        assert!(jpg_url.starts_with("data:image/jpeg;base64,"));
        let decoded_jpg_raw = base64::engine::general_purpose::STANDARD
            .decode(jpg_url.strip_prefix("data:image/jpeg;base64,").unwrap())
            .unwrap();
        assert_eq!(decoded_jpg_raw.len(), jpg_out_bytes);
        let decoded_jpg = image::load_from_memory(&decoded_jpg_raw).unwrap();
        assert_eq!((decoded_jpg.width(), decoded_jpg.height()), (480, 270));
    }
}
