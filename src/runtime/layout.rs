#[derive(Clone, Copy)]
struct LayoutConfig {
    sidebar_expanded_w: u32,
    sidebar_collapsed_w: u32,
    ai_sidebar_w: u32,
    min_content_w: u32,
    min_ai_sidebar_w: u32,
    app_sidebar_w: u32,
    app_header_h: u32,
}

#[derive(Clone, Copy)]
struct AppLayout {
    window_w: u32,
    window_h: u32,
    scale_factor: f64,
    clip_sidebar_w: u32,
    /// Visible height of the top bar: `toolbar_h`, or its full height while it floats open.
    clip_toolbar_h: u32,
    toolbar_h: u32,
    ai_w: u32,
    sidebar_css_w: f64,
    sidebar_target_css_w: f64,
    rows: ui::chrome::ChromeRows,
    toolbar_css_h: f64,
    ai_css_w: f64,
    app_w: u32,
    app_css_w: f64,
    app_header_h: u32,
    app_body_chrome_owned: bool,
    app_panel_body: Option<Rect>,
    content: Rect,
    devtools: Option<Rect>,
    devtools_header: Option<Rect>,
    devtools_divider: Option<Rect>,
}

// Held pages open unfiltered after this, but uBOL may keep starting.
const UBOL_SYNC_TIMEOUT_MS: u64 = 15000;
// On a starved PC uBOL took up to 27 seconds. Past this it is stuck: reinstall it or give up.
const UBOL_STUCK_TIMEOUT_MS: u64 = 60000;

impl AppLayout {
    fn calculate(
        size: tao::dpi::PhysicalSize<u32>,
        scale_factor: f64,
        state: &AppState,
        config: &LayoutConfig,
    ) -> Self {
        let scale = scale_factor.max(1.0);
        let logical_w = size.width as f64 / scale;
        let logical_h = size.height as f64 / scale;

        // Content fullscreen: hide all chrome, content fills the entire window.
        if state.content_fullscreen {
            return Self {
                window_w: size.width.max(1),
                window_h: size.height.max(1),
                scale_factor: scale,
                clip_sidebar_w: 0,
                clip_toolbar_h: 0,
                toolbar_h: 0,
                ai_w: 0,
                sidebar_css_w: 0.0,
                sidebar_target_css_w: 0.0,
                rows: ui::chrome::ChromeRows::default(),
                toolbar_css_h: 0.0,
                ai_css_w: 0.0,
                app_w: 0,
                app_css_w: 0.0,
                app_header_h: 0,
                app_body_chrome_owned: false,
                app_panel_body: None,
                content: Rect {
                    x: 0,
                    y: 0,
                    width: size.width.max(1),
                    height: size.height.max(1),
                },
                devtools: None,
                devtools_header: None,
                devtools_divider: None,
            };
        }

        let is_horizontal = matches!(
            state.settings.appearance.tab_layout,
            crate::config::TabLayout::Horizontal
        );
        let is_auto_hide = !is_horizontal
            && matches!(
                state.settings.appearance.sidebar_mode,
                crate::config::SidebarMode::AutoHide
            );
        let is_compact = !is_horizontal
            && matches!(
                state.settings.appearance.sidebar_mode,
                crate::config::SidebarMode::Compact
            );
        let min_content_w = config.min_content_w as f64;
        let expanded_w = (config.sidebar_expanded_w as f64).min((logical_w - min_content_w).max(0.0));
        let sidebar_target_css_w = if is_horizontal {
            0.0
        } else if is_auto_hide {
            // Pinned auto-hide sidebar is solid and pushes content aside; unpinned it is
            // a zero-width overlay (the floating sidebar paints on top of full-width
            // content, so the content WebView stays full width and is visually clipped).
            if state.sidebar_pinned {
                expanded_w
            } else {
                0.0
            }
        } else if is_compact || state.sidebar_collapsed {
            config.sidebar_collapsed_w as f64
        } else {
            expanded_w
        };
        let sidebar_css_w = if !is_horizontal && !is_auto_hide {
            state.sidebar_clip_w_override.map_or(sidebar_target_css_w, |width| {
                width.min(expanded_w.max(config.sidebar_collapsed_w as f64))
            })
        } else {
            sidebar_target_css_w
        };

        // AI sidebar pushes content from the right.
        let ai_css_w = if state.ai_sidebar_open {
            let max_for_ai = (logical_w - min_content_w).max(0.0);
            (config.ai_sidebar_w as f64)
                .min(max_for_ai)
                .max((config.min_ai_sidebar_w as f64).min(max_for_ai))
        } else {
            0.0
        };

        let app_css_w = if state.app_sidebar_open {
            let max_for_app = (logical_w - min_content_w).max(0.0);
            (config.app_sidebar_w as f64).min(max_for_app)
        } else {
            0.0
        };

        let rows = ui::chrome::ChromeRows::for_state(state);
        let bar_css_h = f64::from(rows.total()).min(logical_h.max(1.0));
        // A floating top bar takes no space, like the unpinned auto-hide sidebar.
        let bar_floats = state.top_bar_auto_hides();
        let toolbar_css_h = if bar_floats { 0.0 } else { bar_css_h };
        let clip_toolbar_h = if bar_floats && !state.sidebar_auto_hide_open {
            0
        } else {
            logical_to_physical(bar_css_h, scale)
        };
        let sidebar_w = logical_to_physical(sidebar_css_w, scale);

        let clip_sidebar_w = if is_auto_hide && !state.sidebar_pinned {
            // Full width from the first frame of the slide: the UI is see-through beside the
            // sidebar and the page lies under it, so nothing has to follow the moving edge.
            if state.sidebar_auto_hide_open {
                logical_to_physical(config.sidebar_expanded_w as f64, scale)
            } else {
                0
            }
        } else {
            sidebar_w
        };

        let toolbar_h = logical_to_physical(toolbar_css_h, scale);
        let ai_w = logical_to_physical(ai_css_w, scale).min(size.width);
        let app_w = logical_to_physical(app_css_w, scale).min(size.width);
        let right_w = (ai_w + app_w).min(size.width);
        let app_header_h = logical_to_physical(config.app_header_h as f64, scale);

        let content_x = sidebar_w as i32;
        let content_w = size
            .width
            .saturating_sub(right_w)
            .saturating_sub(sidebar_w)
            .max(1);
        let mut content_h = size.height.saturating_sub(toolbar_h).max(1);

        let devtools_open = state
            .tab_manager
            .active_tab_id
            .as_ref()
            .is_some_and(|id| state.devtools_tabs.contains(id));
        let (devtools, devtools_header, devtools_divider) = if devtools_open {
            let dock_h = logical_to_physical(state.devtools_height as f64, scale)
                .min(content_h.saturating_sub(logical_to_physical(140.0, scale)));
            let header_h = logical_to_physical(32.0, scale);
            let divider_h = logical_to_physical(5.0, scale);
            if dock_h > header_h + divider_h {
                content_h -= dock_h;
                let y = toolbar_h + content_h;
                (
                    Some(Rect {
                        x: content_x,
                        y: (y + divider_h + header_h) as i32,
                        width: content_w,
                        height: dock_h - header_h - divider_h,
                    }),
                    Some(Rect {
                        x: content_x,
                        y: (y + divider_h) as i32,
                        width: content_w,
                        height: header_h,
                    }),
                    Some(Rect {
                        x: content_x,
                        y: y as i32,
                        width: content_w,
                        height: divider_h,
                    }),
                )
            } else {
                (None, None, None)
            }
        } else {
            (None, None, None)
        };

        let app_body_chrome_owned = state.app_sidebar_open && state.app_panel_active.is_none();
        let app_panel_body = if state.app_sidebar_open && state.app_panel_active.is_some() {
            let body_h = size
                .height
                .saturating_sub(toolbar_h + app_header_h)
                .max(1);
            Some(Rect {
                x: size.width.saturating_sub(app_w) as i32,
                y: (toolbar_h + app_header_h) as i32,
                width: app_w.max(1),
                height: body_h,
            })
        } else {
            None
        };

        Self {
            window_w: size.width.max(1),
            window_h: size.height.max(1),
            scale_factor: scale,
            clip_sidebar_w,
            clip_toolbar_h,
            toolbar_h,
            ai_w,
            sidebar_css_w,
            sidebar_target_css_w,
            rows,
            toolbar_css_h,
            ai_css_w,
            app_w,
            app_css_w,
            app_header_h,
            app_body_chrome_owned,
            app_panel_body,
            content: Rect {
                x: content_x,
                y: toolbar_h as i32,
                width: content_w,
                height: content_h,
            },
            devtools,
            devtools_header,
            devtools_divider,
        }
    }
}

fn logical_to_physical(value: f64, scale_factor: f64) -> u32 {
    (value * scale_factor).round().max(0.0) as u32
}

fn watch_load(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    watches: &mut HashMap<String, u64>,
    next: &mut u64,
    tab_id: String,
    url: String,
) {
    let proxy = proxy.clone();
    let url = crate::utils::url::clean_tracking_url(&url);
    *next = next.wrapping_add(1).max(1);
    let watch = *next;
    clear_load_watches(watches, &tab_id);
    watches.insert(app::load_key(&tab_id, &url), watch);
    let probe_proxy = proxy.clone();
    let probe_tab = tab_id.clone();
    let probe_url = url.clone();
    rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(BLACK_PROBE_AFTER)).await;
        let _ = probe_proxy.send_event(AppEvent::ContentBlackProbe {
            tab_id: probe_tab,
            url: probe_url,
            watch,
        });
    });
    rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(LOAD_STALL_AFTER)).await;
        let _ = proxy.send_event(AppEvent::ContentLoadStalled { tab_id, url, watch });
    });
}

fn arm_cover_watch(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    id: &mut u64,
) {
    *id = id.wrapping_add(1).max(1);
    let watch_id = *id;
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(COVER_MAX_MS)).await;
        let _ = proxy.send_event(AppEvent::CoverWatchdog { id: watch_id });
    });
}

fn arm_newtab_hold_watch(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    id: u64,
) {
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(NEWTAB_HOLD_MAX_MS)).await;
        let _ = proxy.send_event(AppEvent::NewtabHoldTimeout { id });
    });
}

fn arm_app_panel_sleep(
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    id: &mut u64,
) -> tokio::task::JoinHandle<()> {
    *id = id.wrapping_add(1).max(1);
    let sleep_id = *id;
    let proxy = proxy.clone();
    rt.spawn(async move {
        tokio::time::sleep(APP_PANEL_SLEEP_AFTER).await;
        let _ = proxy.send_event(AppEvent::AppPanelSleep { id: sleep_id });
    })
}

fn refresh_nav_buttons(
    chrome: &WebView,
    content_views: &HashMap<String, WebView>,
    state: &mut AppState,
) {
    let Some(id) = state.tab_manager.active_tab_id.clone() else {
        return;
    };
    let Some(wv) = content_views.get(&id) else {
        return;
    };
    #[cfg(windows)]
    let (back, fwd) = (
        wv.can_go_back().unwrap_or(false),
        wv.can_go_forward().unwrap_or(false),
    );
    #[cfg(not(windows))]
    let (back, fwd) = {
        let _ = wv;
        (false, false)
    };
    let loading = state
        .tab_manager
        .get_tab(&id)
        .map(|t| t.status == crate::browser::tab::TabStatus::Loading)
        .unwrap_or(false);
    if let Some(tab) = state.tab_manager.get_tab_mut(&id) {
        tab.engine_can_back = Some(back);
        tab.engine_can_forward = Some(fwd);
    }
    let _ = chrome.evaluate_script(&format!(
        "window.__neura && window.__neura.updateNavState({},{},{})",
        back, fwd, loading
    ));
}

fn webview_cookie_db_exists(data_dir: &std::path::Path) -> bool {
    let base = data_dir.join("webview_data");
    [
        base.join("EBWebView")
            .join("Default")
            .join("Network")
            .join("Cookies"),
        base.join("Default").join("Network").join("Cookies"),
    ]
    .iter()
    .any(|path| path.is_file())
}

#[derive(Default)]
struct UbolGate {
    generation: u64,
    running: bool,
    // Startup failed or is late: pages load unfiltered, and uBOL starts without holding them.
    failed: bool,
    enabled: Option<bool>,
    // Sites uBOL was told to leave alone. A sync without a tab uses the chrome WebView.
    sites: Vec<String>,
    owner: Option<String>,
    reloads: HashMap<String, String>,
    probe: Option<WebView>,
    // Hidden uBOL page that reads the blocked count. Kept alive until uBOL is
    // reloaded/disabled, the extension renderer exits, or scripting it fails.
    counter: Option<WebView>,
    // File recording the uBOL copy that last became ready. None (Incognito): always reinstall.
    stamp: Option<std::path::PathBuf>,
    // Written to `stamp` once the reinstall or late start now running reports ready.
    pending_stamp: Option<String>,
    // This start uses the copy WebView2 already has, without reinstalling it.
    reused: bool,
}

impl UbolGate {
    fn close_pages(&mut self) {
        self.probe = None;
        self.counter = None;
    }

    fn holds_navigation(&self, tab_id: &str, url: &str) -> bool {
        self.running && self.reloads.get(tab_id).is_some_and(|held| app::same_nav(held, url))
    }
}

fn ubol_dir(data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let source = bundled_ubol_dir()?;
    match runtime_ubol_dir(data_dir, &source) {
        Ok(dir) => Some(dir),
        Err(err) => {
            tracing::warn!("ubol: runtime copy failed: {}", err);
            Some(source)
        }
    }
}

fn bundled_ubol_dir() -> Option<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(base) = exe.parent() {
            dirs.push(base.join("assets").join("extensions").join("ubol"));
            dirs.push(base.join("extensions").join("ubol"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("assets").join("extensions").join("ubol"));
    }
    dirs.push(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("extensions")
            .join("ubol"),
    );
    dirs.into_iter()
        .find(|dir| dir.join("manifest.json").exists())
}

fn runtime_ubol_dir(
    data_dir: &std::path::Path,
    source: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    // Not "ubol": profiles from before v1.0.45 still list an extension with a path-based ID
    // there, and WebView2 loads neither extension while two IDs share one folder.
    let dest = data_dir.join("extensions").join("ubol-v2");
    let old = data_dir.join("extensions").join("ubol");
    let current = ubol_manifests_match(source, &dest);
    // The old folder is back when an older Ventus ran, which registered uBOL from there again.
    if !current || old.exists() {
        let _ = std::fs::remove_file(ubol_stamp_path(data_dir));
    }
    if !current {
        replace_ubol_copy(source, &dest)?;
    }
    let _ = std::fs::remove_dir_all(old);
    Ok(dest)
}

fn replace_ubol_copy(source: &std::path::Path, dest: &std::path::Path) -> anyhow::Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing extension parent"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join("ubol_tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    copy_dir(source, &tmp)?;
    let _ = std::fs::remove_dir_all(dest);
    match std::fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_dir_all(dest);
            copy_dir(&tmp, dest)?;
            let _ = std::fs::remove_dir_all(&tmp);
            if !dest.join("manifest.json").exists() {
                return Err(err.into());
            }
            Ok(())
        }
    }
}

fn ubol_stamp_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("extensions").join("ubol-ready.txt")
}

fn ubol_manifests_match(source: &std::path::Path, dest: &std::path::Path) -> bool {
    let src = source.join("manifest.json");
    let dst = dest.join("manifest.json");
    if !dst.exists() {
        return false;
    }
    match (std::fs::read(src), std::fs::read(dst)) {
        (Ok(src), Ok(dst)) => src == dst,
        _ => false,
    }
}

fn copy_dir(source: &std::path::Path, dest: &std::path::Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&from, &to)?;
        } else if ty.is_file() {
            std::fs::copy(from, to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod ubol_update_tests {
    use super::*;

    #[test]
    fn extension_refresh_replaces_rules_and_removes_obsolete_files() {
        let root = std::env::temp_dir().join(format!("ventus-ubol-{}", uuid::Uuid::new_v4()));
        let source = root.join("bundle");
        let data = root.join("data");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("manifest.json"), r#"{"version":"1"}"#).unwrap();
        std::fs::write(source.join("rules.json"), "old rules").unwrap();

        let dest = runtime_ubol_dir(&data, &source).unwrap();
        assert!(ubol_manifests_match(&source, &dest));
        std::fs::write(dest.join("obsolete.json"), "obsolete rules").unwrap();
        std::fs::write(source.join("manifest.json"), r#"{"version":"2"}"#).unwrap();
        std::fs::write(source.join("rules.json"), "new rules").unwrap();
        assert!(!ubol_manifests_match(&source, &dest));

        assert_eq!(runtime_ubol_dir(&data, &source).unwrap(), dest);
        assert_eq!(
            std::fs::read_to_string(dest.join("rules.json")).unwrap(),
            "new rules"
        );
        assert!(!dest.join("obsolete.json").exists());
        assert!(ubol_manifests_match(&source, &dest));

        std::fs::remove_file(source.join("manifest.json")).unwrap();
        std::fs::remove_file(dest.join("manifest.json")).unwrap();
        std::fs::create_dir(source.join("manifest.json")).unwrap();
        std::fs::create_dir(dest.join("manifest.json")).unwrap();
        assert!(!ubol_manifests_match(&source, &dest));
        std::fs::remove_dir_all(root).unwrap();
    }

    struct Setup {
        root: std::path::PathBuf,
        source: std::path::PathBuf,
        data: std::path::PathBuf,
    }

    impl Setup {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("ventus-ubol-{}", uuid::Uuid::new_v4()));
            let (source, data) = (root.join("bundle"), root.join("data"));
            std::fs::create_dir_all(&source).unwrap();
            std::fs::write(source.join("manifest.json"), r#"{"version":"1"}"#).unwrap();
            std::fs::write(source.join("background.js"), "old code").unwrap();
            Self { root, source, data }
        }

        /// One app start: refresh the copy, plan the sync, report `ready`. True = reinstalled.
        fn start(&self, webview: &str, ready: bool) -> bool {
            let dir = runtime_ubol_dir(&self.data, &self.source).unwrap();
            let mut gate = UbolGate {
                generation: 1,
                running: true,
                stamp: Some(ubol_stamp_path(&self.data)),
                ..Default::default()
            };
            let reinstall = plan_ubol_sync(&mut gate, ubol_stamp(&dir, webview));
            assert!(finish_ubol_sync(&mut gate, 1, !ready));
            reinstall
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn copy_leaves_the_folder_that_old_extension_ids_point_to() {
        let setup = Setup::new();
        let old = setup.data.join("extensions").join("ubol");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("manifest.json"), r#"{"version":"1"}"#).unwrap();

        let dest = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        assert_ne!(dest, old);
        assert!(dest.join("background.js").exists());
        assert!(!old.exists());
    }

    #[test]
    fn unchanged_extension_is_reinstalled_only_once() {
        let setup = Setup::new();
        assert!(setup.start("159", true));
        assert!(!setup.start("159", true));
        assert!(!setup.start("159", true));
    }

    #[test]
    fn changed_extension_is_reinstalled() {
        let setup = Setup::new();
        setup.start("159", true);
        std::fs::write(setup.source.join("manifest.json"), r#"{"version":"2"}"#).unwrap();
        std::fs::write(setup.source.join("background.js"), "new code").unwrap();
        assert!(setup.start("159", true));
        assert!(!setup.start("159", true));
    }

    #[test]
    fn leftover_record_does_not_vouch_for_a_changed_extension() {
        let setup = Setup::new();
        setup.start("159", true);
        let path = ubol_stamp_path(&setup.data);
        let old = std::fs::read(&path).unwrap();
        std::fs::write(setup.source.join("manifest.json"), r#"{"version":"2"}"#).unwrap();
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        // As if the record was locked and could not be deleted.
        std::fs::write(&path, old).unwrap();
        let mut gate = UbolGate {
            stamp: Some(path),
            ..Default::default()
        };
        assert!(plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
    }

    #[test]
    fn code_copied_again_under_the_same_manifest_is_reinstalled() {
        let setup = Setup::new();
        setup.start("159", true);
        std::fs::write(setup.source.join("background.js"), "new code").unwrap();
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        std::fs::remove_file(dir.join("manifest.json")).unwrap();
        assert!(setup.start("159", true));
    }

    #[test]
    fn new_webview2_version_reinstalls() {
        let setup = Setup::new();
        setup.start("159", true);
        assert!(!setup.start("159", true));
        assert!(setup.start("160", true));
    }

    #[test]
    fn start_that_never_got_ready_is_not_trusted_next_time() {
        let setup = Setup::new();
        assert!(setup.start("159", false));
        assert!(setup.start("159", true));
        assert!(!setup.start("159", true));
    }

    #[test]
    fn older_ventus_running_in_between_forces_a_reinstall() {
        // It registers uBOL from its own folder again, so WebView2 may run that code.
        let setup = Setup::new();
        setup.start("159", true);
        assert!(!setup.start("159", true));
        std::fs::create_dir_all(setup.data.join("extensions").join("ubol")).unwrap();
        assert!(setup.start("159", true));
    }

    #[test]
    fn only_a_reinstall_is_recorded_as_ready() {
        let setup = Setup::new();
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        let path = ubol_stamp_path(&setup.data);
        // A site change, or a second window, syncs a copy it did not install.
        let mut gate = UbolGate {
            generation: 1,
            running: true,
            enabled: Some(true),
            stamp: Some(path.clone()),
            ..Default::default()
        };
        assert!(!plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
        assert!(!gate.reused);
        assert!(finish_ubol_sync(&mut gate, 1, false));
        assert!(!path.exists());
        assert!(setup.start("159", true));
        assert!(path.exists());
    }

    #[test]
    fn switching_the_blocker_off_forces_a_reinstall() {
        // A disabled extension never finishes starting again, so sync_ubol replaces it. Planned as
        // a reuse, that reinstall would not be recorded.
        let setup = Setup::new();
        setup.start("159", true);
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        let mut gate = UbolGate {
            generation: 2,
            running: true,
            enabled: Some(true),
            stamp: Some(ubol_stamp_path(&setup.data)),
            ..Default::default()
        };
        assert!(finish_ubol_disable(&mut gate, 2));
        assert!(plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
        assert!(!gate.reused);
    }

    #[test]
    fn incognito_always_reinstalls() {
        let setup = Setup::new();
        setup.start("159", true);
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        let mut gate = UbolGate::default();
        assert!(plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
    }

    #[test]
    fn reused_copy_that_never_gets_ready_is_reinstalled_once() {
        let setup = Setup::new();
        setup.start("159", true);
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        let mut gate = UbolGate {
            generation: 5,
            running: true,
            stamp: Some(ubol_stamp_path(&setup.data)),
            ..Default::default()
        };
        assert!(!plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
        assert!(!ubol_needs_reinstall(&gate, 5, true));
        assert!(!ubol_needs_reinstall(&gate, 4, false));
        assert!(ubol_needs_reinstall(&gate, 5, false));

        // Even if the record could not be deleted, the retry reinstalls and cannot loop.
        assert!(plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
        assert!(!ubol_needs_reinstall(&gate, 5, false));
    }

    #[test]
    fn late_reused_copy_is_trusted_again_only_once_it_is_ready() {
        let setup = Setup::new();
        setup.start("159", true);
        let dir = runtime_ubol_dir(&setup.data, &setup.source).unwrap();
        let path = ubol_stamp_path(&setup.data);
        let late = || {
            let mut gate = UbolGate {
                generation: 1,
                running: true,
                stamp: Some(path.clone()),
                ..Default::default()
            };
            assert!(!plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
            assert!(release_late_ubol(&mut gate, 1));
            // Closing Ventus now must not leave a record that vouches for a stuck copy.
            assert!(!path.exists());
            gate
        };

        assert!(finish_ubol_sync(&mut late(), 1, false));
        assert!(!setup.start("159", true));

        // Never ready: the last limit still reinstalls it.
        let mut gate = late();
        assert!(ubol_needs_reinstall(&gate, 1, false));
        assert!(plan_ubol_sync(&mut gate, ubol_stamp(&dir, "159")));
    }
}

fn ubol_sites(state: &AppState, incognito: bool) -> Vec<String> {
    let mut sites: Vec<String> = crate::adblock::BUILTIN_AD_BLOCK_EXCEPTION_HOSTS
        .iter()
        .map(|host| host.to_string())
        .chain(state.ad_block_engine.exceptions().iter().cloned())
        .chain(
            state.session_ad_block_exceptions[usize::from(incognito)]
                .iter()
                .cloned(),
        )
        .filter(|host| !host.is_empty())
        .collect();
    sites.sort();
    sites.dedup();
    sites
}

fn ubol_ready(gate: &UbolGate, sites: &[String]) -> bool {
    !gate.running && gate.enabled == Some(true) && gate.sites == sites
}

fn is_web_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[allow(clippy::too_many_arguments)]
fn ensure_ubol_ready(
    gate: &mut UbolGate,
    incognito: bool,
    sites: Vec<String>,
    views: &HashMap<String, WebView>,
    tab_id: &str,
    dir: Option<&std::path::Path>,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) -> bool {
    let Some(dir) = dir else {
        return false;
    };
    // A closed view never answers, so let another tab take over.
    let orphaned = gate.probe.is_none()
        && gate.owner.as_ref().is_some_and(|owner| !views.contains_key(owner));
    if gate.running && !orphaned {
        return true;
    }
    let Some(wv) = views.get(tab_id) else {
        return false;
    };
    start_ubol_sync(gate, incognito, sites, wv, Some(tab_id), dir, proxy, rt);
    true
}

#[allow(clippy::too_many_arguments)]
fn start_ubol_sync(
    gate: &mut UbolGate,
    incognito: bool,
    sites: Vec<String>,
    view: &WebView,
    owner: Option<&str>,
    dir: &std::path::Path,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    if gate.enabled != Some(true) {
        gate.counter = None;
    }
    let stamp = wry::webview_version()
        .ok()
        .and_then(|version| ubol_stamp(dir, &version));
    let refresh = plan_ubol_sync(gate, stamp);
    gate.sites = sites;
    gate.owner = owner.map(str::to_owned);
    gate.generation = gate.generation.wrapping_add(1).max(1);
    let generation = gate.generation;
    gate.running = true;
    tracing::info!(target: "ventus::ubol", generation, incognito, tab = ?owner, reused = gate.reused, "ubol: initialization started");
    let proxy_done = proxy.clone();
    browser::extensions::sync_ubol(view, dir, true, refresh, move |extension_id| {
        let _ = proxy_done.send_event(AppEvent::UbolExtensionEnabled {
            generation,
            incognito,
            extension_id,
        });
    });
    let proxy_timeout = proxy.clone();
    rt.spawn(async move {
        let more = UBOL_STUCK_TIMEOUT_MS - UBOL_SYNC_TIMEOUT_MS;
        for (wait, stuck) in [(UBOL_SYNC_TIMEOUT_MS, false), (more, true)] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let _ = proxy_timeout.send_event(AppEvent::UbolSyncTimeout {
                generation,
                incognito,
                stuck,
            });
        }
    });
}

fn active_navigation_held_for_ubol(state: &AppState, normal: &UbolGate, private: &UbolGate) -> bool {
    let Some(tab) = state.tab_manager.active_tab() else {
        return false;
    };
    let gate = if state.tab_manager.tab_is_incognito(&tab.id) { private } else { normal };
    gate.holds_navigation(&tab.id, &tab.url)
}

/// A new tab shows nothing until its first response arrives (WebView2's Source stays
/// about:blank until commit), so dropping the cover early only reveals an empty page.
fn build_ubol_probe(
    window: &tao::window::Window,
    context: &mut wry::WebContext,
    extension_id: &str,
    sites: &[String],
    incognito: bool,
    generation: u64,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
) -> anyhow::Result<WebView> {
    let script = include_str!("../ui/ubol-ready.js")
        .replace("__UBOL_SITES__", &serde_json::to_string(sites)?)
        .replace("__ANTI_FRAUD__", include_str!("../ui/antifraud.json"));
    let proxy = proxy.clone();
    build_ubol_page(window, context, extension_id, "dashboard.html", &script, move |value| {
        if let Some(ready) = value.get("ready").and_then(|v| v.as_bool()) {
            tracing::info!(target: "ventus::ubol", incognito, details = %value, "ubol: readiness checked");
            let _ = proxy.send_event(AppEvent::UbolSyncComplete {
                generation,
                incognito,
                ready,
            });
        }
    })
}

const UBOL_COUNTER_NORMAL_ID: &str = "__ubol_counter__";
const UBOL_COUNTER_INCOGNITO_ID: &str = "__ubol_counter_incognito__";

/// Drops the cached counter WebView only when its extension renderer actually exited.
/// Transient unresponsiveness (`fatal == false`) under heavy CPU load leaves it intact
/// so we never trigger a synchronous WebView rebuild loop while the system is busy.
fn handle_ubol_counter_process_failed(
    tab_id: &str,
    fatal: bool,
    normal: &mut UbolGate,
    incognito: &mut UbolGate,
) -> bool {
    let gate = match tab_id {
        UBOL_COUNTER_NORMAL_ID => normal,
        UBOL_COUNTER_INCOGNITO_ID => incognito,
        _ => return false,
    };
    if fatal {
        gate.counter = None;
    }
    true
}

/// Asks uBOL for its own per-tab count, so nothing runs in the web page and nothing is logged.
/// The page is kept: building a WebView blocks the UI, asking an existing one does not.
#[allow(clippy::too_many_arguments)]
fn ask_blocked_count(
    gate: &mut UbolGate,
    window: &tao::window::Window,
    context: &mut wry::WebContext,
    extension_id: &str,
    tab_id: &str,
    tab_url: &str,
    incognito: bool,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
) -> anyhow::Result<()> {
    let ask = format!(
        "window.countBlocked&&countBlocked({},{})",
        serde_json::to_string(tab_id)?,
        serde_json::to_string(tab_url)?
    );
    if let Some(counter) = &gate.counter {
        if counter.evaluate_script(&ask).is_ok() {
            return Ok(());
        }
    }
    let script = format!("{}\n{ask}", include_str!("../ui/ubol-count.js"));
    let proxy_msg = proxy.clone();
    let page = "web_accessible_resources/noop.html";
    let id = if incognito { UBOL_COUNTER_INCOGNITO_ID } else { UBOL_COUNTER_NORMAL_ID };
    let counter = build_ubol_page(window, context, extension_id, page, &script, move |value| {
        let _ = proxy_msg.send_event(if value["gone"] == true {
            // As useless as a crashed page: drop it, and the next read builds a new one.
            AppEvent::ContentProcessFailed { tab_id: id.to_owned(), fatal: true }
        } else {
            AppEvent::BlockedCount {
                tab_id: value["tab_id"].as_str().unwrap_or_default().to_owned(),
                count: value["count"].as_u64().and_then(|n| n.try_into().ok()),
            }
        });
    })?;
    #[cfg(windows)]
    attach_process_failed_handler(&counter, proxy.clone(), id.to_owned(), incognito);
    gate.counter = Some(counter);
    Ok(())
}

/// A hidden page of the extension itself, where `script` can call its APIs.
fn build_ubol_page(
    window: &tao::window::Window,
    context: &mut wry::WebContext,
    extension_id: &str,
    page: &str,
    script: &str,
    on_message: impl Fn(serde_json::Value) + 'static,
) -> anyhow::Result<WebView> {
    anyhow::ensure!(
        !extension_id.is_empty() && extension_id.bytes().all(|b| (b'a'..=b'p').contains(&b)),
        "invalid extension ID"
    );
    let url = format!("chrome-extension://{extension_id}/{page}");
    let allowed = url.clone();
    Ok(WebViewBuilder::new_as_child(window)
        .with_web_context(context)
        .with_bounds(Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        })
        .with_visible(false)
        // A hidden probe never needs focus, and MoveFocus on it can fail with E_INVALIDARG.
        .with_focused(false)
        .with_devtools(cfg!(debug_assertions))
        .with_initialization_script(script)
        .with_navigation_handler(move |target| target == allowed)
        .with_new_window_req_handler(|_| false)
        .with_ipc_handler(move |request| {
            if let Ok(value) = serde_json::from_str(request.body()) {
                on_message(value);
            }
        })
        .with_url(url)
        .build()?)
}

fn finish_ubol_sync(gate: &mut UbolGate, generation: u64, timeout: bool) -> bool {
    if !gate.running || gate.generation != generation {
        return false;
    }
    gate.running = false;
    gate.probe = None;
    let stamp = gate.pending_stamp.take().filter(|_| !timeout);
    if let (Some(path), Some(stamp)) = (&gate.stamp, stamp) {
        if let Err(err) = std::fs::write(path, stamp) {
            tracing::warn!(target: "ventus::ubol", %err, "ubol: could not record the ready copy");
        }
    }
    if timeout {
        gate.enabled = None;
        gate.failed = true;
        tracing::warn!(target: "ventus::ubol", generation, "ubol: initialization failed or timed out");
    } else {
        gate.enabled = Some(true);
        gate.failed = false;
        tracing::info!(target: "ventus::ubol", generation, "ubol: rules and content scripts ready");
    }
    true
}

/// uBOL is still starting after the first limit: stop holding pages, but let it finish.
/// False if this start is over or holds no pages.
fn release_late_ubol(gate: &mut UbolGate, generation: u64) -> bool {
    if !gate.running || gate.generation != generation || gate.failed {
        return false;
    }
    gate.failed = true;
    // If Ventus closes before uBOL is ready, the next start must not trust this copy.
    if let (true, Some(path)) = (gate.reused, &gate.stamp) {
        gate.pending_stamp = std::fs::read_to_string(path).ok();
        let _ = std::fs::remove_file(path);
    }
    tracing::warn!(target: "ventus::ubol", generation, "ubol: still starting; pages load without it");
    true
}

/// `checking`: uBOL is installed and only its readiness answer is missing. Before that, or
/// during another disable, switching it off would race the change WebView2 is making.
fn ubol_can_switch_off(gate: &UbolGate, checking: bool) -> bool {
    gate.enabled != Some(false) && (!gate.running || (gate.failed && checking))
}

/// Identifies the uBOL copy in `dir` and the WebView2 version it runs on.
fn ubol_stamp(dir: &std::path::Path, webview: &str) -> Option<String> {
    let manifest = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    Some(format!("{webview}\n{manifest}"))
}

/// Decides whether this sync reinstalls uBOL (`true`) or uses the copy WebView2 already has.
/// Reuse needs proof that nothing changed since that copy was installed and became ready: after
/// a file change WebView2 keeps running the old code, and the readiness check still passes.
fn plan_ubol_sync(gate: &mut UbolGate, now: Option<String>) -> bool {
    // A site change needs no extension reload.
    let start = gate.enabled != Some(true);
    let recorded = gate
        .stamp
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok());
    let retry = gate.reused;
    gate.reused = start && now.is_some() && recorded == now && !retry;
    let reinstall = start && !gate.reused;
    if let (true, Some(path)) = (reinstall, &gate.stamp) {
        let _ = std::fs::remove_file(path);
    }
    gate.pending_stamp = now.filter(|_| reinstall);
    reinstall
}

/// A reused copy did not become ready. Reinstall it before giving up on this start.
fn ubol_needs_reinstall(gate: &UbolGate, generation: u64, ready: bool) -> bool {
    !ready && gate.reused && gate.running && gate.generation == generation
}

/// The disable for `generation` finished (or timed out). Stale reports are ignored.
fn finish_ubol_disable(gate: &mut UbolGate, generation: u64) -> bool {
    if !gate.running || gate.generation != generation {
        return false;
    }
    gate.running = false;
    gate.probe = None;
    gate.enabled = Some(false);
    // Switching it back on reinstalls uBOL, so there is no copy left to reuse.
    if let Some(path) = &gate.stamp {
        let _ = std::fs::remove_file(path);
    }
    true
}

/// A sync just finished, but the exception list changed while it ran (for example Pause,
/// then Resume right away). Held pages must not load with the old list: sync again first.
fn ubol_needs_resync(gate: &UbolGate, wanted: &[String], blocker_on: bool) -> bool {
    blocker_on && !gate.running && gate.enabled == Some(true) && gate.sites != wanted
}

// None: leave the blocker alone. Some(hold): start it, holding the page only if `hold`.
fn ubol_start_mode(gate: &UbolGate, sites: &[String], loading: bool) -> Option<bool> {
    if gate.running || ubol_ready(gate, sites) || (gate.failed && gate.enabled.is_none()) {
        return None;
    }
    // Reloading a finished page would throw away whatever the user typed into it.
    Some(loading && !gate.failed)
}

#[cfg(test)]
mod ubol_startup_tests {
    use super::*;

    #[test]
    fn cover_waits_only_for_the_queued_navigation() {
        let mut gate = UbolGate {
            running: true,
            reloads: HashMap::from([("tab".into(), "https://example.com/watch".into())]),
            ..Default::default()
        };
        assert!(gate.holds_navigation("tab", "https://example.com/watch"));
        assert!(!gate.holds_navigation("tab", "https://example.com/other"));
        assert!(!gate.holds_navigation("other", "https://example.com/watch"));
        assert!(finish_ubol_sync(&mut gate, 0, true));
        assert!(!gate.holds_navigation("tab", "https://example.com/watch"));
    }

    #[test]
    fn failed_startup_is_not_retried_by_every_event() {
        let mut gate = UbolGate {
            generation: 1,
            running: true,
            ..Default::default()
        };
        assert!(finish_ubol_sync(&mut gate, 1, true));
        assert_eq!(ubol_start_mode(&gate, &[], true), None);
        // Turning the blocker off and on again retries without holding the page.
        gate.enabled = Some(false);
        assert_eq!(ubol_start_mode(&gate, &[], true), Some(false));
        gate.running = true;
        assert_eq!(ubol_start_mode(&gate, &[], true), None);
        assert!(finish_ubol_sync(&mut gate, 1, false));
        assert!(!gate.failed);
    }

    #[test]
    fn late_start_releases_pages_once_and_can_still_finish() {
        let mut gate = UbolGate {
            generation: 2,
            running: true,
            ..Default::default()
        };
        assert!(!release_late_ubol(&mut gate, 1));
        assert!(!gate.failed);
        assert!(release_late_ubol(&mut gate, 2));
        assert!(!release_late_ubol(&mut gate, 2));
        // Pages load unfiltered, and nothing starts a second sync beside this one.
        assert!(gate.failed && gate.running);
        assert_eq!(ubol_start_mode(&gate, &[], true), None);

        assert!(finish_ubol_sync(&mut gate, 2, false));
        assert!(ubol_ready(&gate, &[]));
        assert!(!gate.failed);
        assert!(!release_late_ubol(&mut gate, 2));
    }

    #[test]
    fn switching_off_does_not_wait_for_a_late_start() {
        let gate = |running, failed, enabled| UbolGate {
            running,
            failed,
            enabled,
            ..Default::default()
        };
        assert!(ubol_can_switch_off(&gate(true, true, None), true));
        // Installing or disabling: a second change would race it.
        assert!(!ubol_can_switch_off(&gate(true, true, None), false));
        // Pages are held: only the running sync releases them.
        assert!(!ubol_can_switch_off(&gate(true, false, None), true));
        assert!(ubol_can_switch_off(&gate(false, false, Some(true)), false));
        assert!(!ubol_can_switch_off(&gate(false, false, Some(false)), false));
    }

    #[test]
    fn changed_exceptions_need_a_new_sync() {
        let gate = UbolGate {
            enabled: Some(true),
            sites: vec!["a.test".into()],
            ..Default::default()
        };
        assert!(ubol_ready(&gate, &["a.test".to_string()]));
        assert_eq!(ubol_start_mode(&gate, &["a.test".into()], true), None);
        assert_eq!(ubol_start_mode(&gate, &[], true), Some(true));
    }

    #[test]
    fn only_loading_pages_are_held() {
        let gate = UbolGate {
            enabled: Some(false),
            ..Default::default()
        };
        assert_eq!(ubol_start_mode(&gate, &[], false), Some(false));
        assert_eq!(ubol_start_mode(&gate, &[], true), Some(true));
    }

    #[test]
    fn stale_completion_and_late_timeout_cannot_release_current_navigation() {
        let mut gate = UbolGate {
            generation: 2,
            running: true,
            ..Default::default()
        };
        assert!(!finish_ubol_sync(&mut gate, 1, false));
        assert!(gate.running);
        assert_eq!(gate.enabled, None);
        assert!(finish_ubol_sync(&mut gate, 2, false));
        assert_eq!(gate.enabled, Some(true));
        assert!(!finish_ubol_sync(&mut gate, 2, true));
        assert_eq!(gate.enabled, Some(true));
    }

    #[test]
    fn failure_or_timeout_does_not_claim_protection_is_ready() {
        let mut gate = UbolGate {
            generation: 1,
            running: true,
            ..Default::default()
        };
        assert!(finish_ubol_sync(&mut gate, 1, true));
        assert_eq!(gate.enabled, None);
        assert!(!gate.running);
    }

    #[test]
    fn exceptions_changed_during_a_sync_trigger_another_sync() {
        // Pause started a sync for ["claude.ai"]; Resume emptied the list before it finished.
        let gate = UbolGate {
            enabled: Some(true),
            sites: vec!["claude.ai".into()],
            ..Default::default()
        };
        assert!(ubol_needs_resync(&gate, &[], true));
        assert!(!ubol_needs_resync(&gate, &["claude.ai".to_string()], true));
        // Blocker switched off, or another sync already running: nothing to redo.
        assert!(!ubol_needs_resync(&gate, &[], false));
        let running = UbolGate { running: true, ..gate };
        assert!(!ubol_needs_resync(&running, &[], true));
    }

    #[test]
    fn enabling_waits_for_a_running_disable() {
        let mut gate = UbolGate {
            generation: 3,
            running: true,
            enabled: Some(true),
            ..Default::default()
        };
        // While the disable runs, nothing starts an enable alongside it.
        assert_eq!(ubol_start_mode(&gate, &[], true), None);
        // A stale report cannot end it; the matching one does.
        assert!(!finish_ubol_disable(&mut gate, 2));
        assert!(gate.running);
        assert!(finish_ubol_disable(&mut gate, 3));
        assert_eq!(gate.enabled, Some(false));
        // Now switching it back on starts a fresh enable.
        assert_eq!(ubol_start_mode(&gate, &[], true), Some(true));
        // The disable's timeout arriving later changes nothing.
        assert!(!finish_ubol_disable(&mut gate, 3));
    }

    #[test]
    fn normal_and_private_readiness_are_independent() {
        let mut normal = UbolGate {
            generation: 1,
            running: true,
            ..Default::default()
        };
        let private = UbolGate {
            generation: 1,
            running: true,
            ..Default::default()
        };
        assert!(finish_ubol_sync(&mut normal, 1, false));
        assert_eq!(normal.enabled, Some(true));
        assert_eq!(private.enabled, None);
        assert!(private.running);
    }

    #[test]
    fn counter_process_failed_only_handles_counter_sentinels() {
        let mut normal = UbolGate::default();
        let mut private = UbolGate::default();
        assert!(!handle_ubol_counter_process_failed("tab-1", true, &mut normal, &mut private));
        assert!(!handle_ubol_counter_process_failed("__chrome__", true, &mut normal, &mut private));
        assert!(handle_ubol_counter_process_failed(
            UBOL_COUNTER_NORMAL_ID,
            false,
            &mut normal,
            &mut private
        ));
        assert!(handle_ubol_counter_process_failed(
            UBOL_COUNTER_INCOGNITO_ID,
            true,
            &mut normal,
            &mut private
        ));
    }

    #[test]
    fn stale_cover_stays_open_while_active_tab_waits_for_deferred_wake_build() {
        let wake = ("tab-b".to_string(), "https://example.com".to_string());
        assert!(!should_clear_stale_cover(true, Some("tab-b"), false, Some(&wake)));
        assert!(should_clear_stale_cover(true, Some("tab-c"), false, Some(&wake)));
        assert!(should_clear_stale_cover(true, Some("tab-b"), false, None));
        assert!(!should_clear_stale_cover(true, Some("tab-b"), true, None));
        assert!(!should_clear_stale_cover(false, Some("tab-b"), false, None));
    }
}

#[allow(clippy::too_many_arguments)]
fn load_url_and_watch(
    views: &HashMap<String, WebView>,
    tab_id: &str,
    url: &str,
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    watches: &mut HashMap<String, u64>,
    next: &mut u64,
) -> bool {
    let Some(wv) = views.get(tab_id) else {
        return false;
    };
    let _ = navigate_content_webview(wv, url);
    watch_load(
        rt,
        proxy,
        watches,
        next,
        tab_id.to_string(),
        url.to_string(),
    );
    true
}

#[allow(clippy::too_many_arguments)]
fn load_url_or_gate_ubol(
    views: &HashMap<String, WebView>,
    tab_id: &str,
    url: &str,
    state: &AppState,
    normal_gate: &mut UbolGate,
    incognito_gate: &mut UbolGate,
    dir: Option<&std::path::Path>,
    window: &tao::window::Window,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    incognito_web_context: &mut Option<wry::WebContext>,
    shared_dl_dir: &std::sync::Arc<std::sync::Mutex<DownloadPrefs>>,
    browser_args: &str,
    watches: &mut HashMap<String, u64>,
    next: &mut u64,
) {
    let incognito = state.tab_manager.tab_is_incognito(tab_id);
    let gate = if incognito {
        incognito_gate
    } else {
        normal_gate
    };
    let sites = ubol_sites(state, incognito);
    let wanted = state.settings.privacy.ad_blocker_enabled
        && is_web_url(url)
        && !ubol_ready(gate, &sites);
    if wanted && gate.failed {
        let _ = ensure_ubol_ready(gate, incognito, sites, views, tab_id, dir, proxy, rt);
    } else if wanted && dir.is_some() {
        // Queue the latest URL only; nothing reaches the network before script registration.
        gate.reloads.insert(tab_id.to_string(), url.to_string());
        if ensure_ubol_ready(gate, incognito, sites, views, tab_id, dir, proxy, rt) {
            tracing::info!(target: "ventus::ubol", incognito, tab = %tab_id, "ubol: navigation held until initialization completes");
            return;
        }
        gate.reloads.remove(tab_id);
    }
    let _ = (window, incognito_web_context, shared_dl_dir, browser_args);
    let _ = load_url_and_watch(views, tab_id, url, rt, proxy, watches, next);
}

fn load_ubol_pending_pages(
    gate: &mut UbolGate,
    views: &HashMap<String, WebView>,
    state: &AppState,
    rt: &tokio::runtime::Runtime,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    watches: &mut HashMap<String, u64>,
    next: &mut u64,
) {
    let reloads = std::mem::take(&mut gate.reloads);
    for (tab_id, url) in reloads {
        let same_tab = state
            .tab_manager
            .get_tab(&tab_id)
            .map(|tab| app::same_nav(&tab.url, &url))
            .unwrap_or(false);
        let same_pending = state
            .pending_nav_urls
            .get(&tab_id)
            .map(|pending| app::same_nav(pending, &url))
            .unwrap_or(false);
        if !same_tab && !same_pending {
            continue;
        }
        if load_url_and_watch(views, &tab_id, &url, rt, proxy, watches, next) {
            tracing::info!(target: "ventus::ubol", tab = %tab_id, url = %crate::utils::url::log_url(&url), "ubol: starting queued navigation after initialization");
        }
    }
}

fn sync_active_ubol(
    views: &HashMap<String, WebView>,
    state: &AppState,
    dir: Option<&std::path::Path>,
    normal_gate: &mut UbolGate,
    incognito_gate: &mut UbolGate,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    let Some(dir) = dir else {
        return;
    };
    let Some(tab) = state.tab_manager.active_tab() else {
        return;
    };
    let id = &tab.id;
    let Some(wv) = views.get(id) else {
        return;
    };
    let incognito = state.tab_manager.tab_is_incognito(id);
    let gate = if incognito {
        incognito_gate
    } else {
        normal_gate
    };
    if !state.settings.privacy.ad_blocker_enabled {
        if ubol_can_switch_off(gate, gate.probe.is_some()) {
            // Track the disable like a sync. Turning the blocker back on then waits for it;
            // before, the enable raced it and a late disable could switch uBOL off again
            // while Settings said it was on.
            gate.generation = gate.generation.wrapping_add(1).max(1);
            let generation = gate.generation;
            gate.running = true;
            gate.owner = Some(id.clone());
            gate.close_pages();
            tracing::info!(target: "ventus::ubol", generation, incognito, "ubol: disabling");
            let proxy_done = proxy.clone();
            browser::extensions::sync_ubol(wv, dir, false, false, move |_| {
                let _ = proxy_done.send_event(AppEvent::UbolDisabled { generation, incognito });
            });
            let proxy_timeout = proxy.clone();
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(UBOL_SYNC_TIMEOUT_MS)).await;
                let _ = proxy_timeout.send_event(AppEvent::UbolDisabled { generation, incognito });
            });
        }
        return;
    }
    if !is_web_url(&tab.url) {
        return;
    }
    let sites = ubol_sites(state, incognito);
    if let Some(hold) = ubol_start_mode(gate, &sites, active_tab_loading(state)) {
        // Covers native links that start before the blocker is ready.
        if hold {
            gate.reloads.insert(id.clone(), tab.url.clone());
            #[cfg(windows)]
            let _ = unsafe { wv.controller().CoreWebView2().and_then(|core| core.Stop()) };
        }
        let _ = ensure_ubol_ready(gate, incognito, sites, views, id, Some(dir), proxy, rt);
    }
}

fn restore_startup_cookies(
    wv: &WebView,
    incognito: bool,
    cookies: &[cookie_store::CookieRecord],
    restored: &mut bool,
) {
    if incognito || *restored || cookies.is_empty() {
        return;
    }
    *restored = true;
    let have = browser::cookie_manager::snapshot_settled(wv, Duration::from_millis(3000));
    let have_keys: HashSet<(String, String, String)> = have
        .iter()
        .map(|c| (c.domain.clone(), c.path.clone(), c.name.clone()))
        .collect();
    let missing: Vec<cookie_store::CookieRecord> = cookies
        .iter()
        .filter(|c| !have_keys.contains(&(c.domain.clone(), c.path.clone(), c.name.clone())))
        .cloned()
        .collect();
    tracing::warn!(
        target: "ventus::autolog",
        loaded = have.len(),
        backup = cookies.len(),
        injecting = missing.len(),
        "cookie heal: WebView2 profile had no cookie DB, replaying the backup"
    );
    if !missing.is_empty() {
        browser::cookie_manager::restore_cookies(wv, &missing);
    }
}

fn save_open_cookies(
    content_views: &HashMap<String, WebView>,
    state: &AppState,
    data_dir: &std::path::Path,
) {
    let t0 = std::time::Instant::now();
    let Ok(conn) = cookie_store::open(data_dir) else {
        return;
    };
    // Every non-incognito tab shares ONE WebView2 profile (`content_web_context`), so its
    // cookie store is identical across all of them — `GetCookies("")` on any one normal tab
    // returns the whole shared set. Snapshotting per tab therefore re-reads the same cookies
    // N times, and each snapshot is a synchronous COM round trip that parks the UI thread for
    // up to ~900 ms. On shutdown with several tabs open that stacks into multiple seconds of a
    // frozen ("Not Responding") window. Take a SINGLE snapshot from one non-incognito tab
    // (prefer the active one) instead. Incognito tabs use a separate, intentionally ephemeral
    // context and are never persisted, so they are skipped entirely.
    let snapshot_wv = state
        .tab_manager
        .active_tab_id
        .as_deref()
        .filter(|id| !state.tab_manager.tab_is_incognito(id))
        .and_then(|id| content_views.get(id))
        .or_else(|| {
            content_views
                .iter()
                .find(|(tid, _)| !state.tab_manager.tab_is_incognito(tid))
                .map(|(_, wv)| wv)
        });
    let mut saved = 0usize;
    if let Some(wv) = snapshot_wv {
        let cookies = browser::cookie_manager::snapshot(wv, Duration::from_millis(900));
        saved = cookies.len();
        if !cookies.is_empty() {
            let _ = cookie_store::save(&conn, &cookies);
        }
    }
    let _ = cookie_store::purge_expired(&conn);
    tracing::info!(
        target: "ventus::shutdown",
        cookies = saved,
        elapsed_ms = t0.elapsed().as_millis() as u64,
        "save_open_cookies: shared-profile snapshot done"
    );
}

fn clear_load_watches(watches: &mut HashMap<String, u64>, tab_id: &str) {
    let key = format!("{}\n", tab_id);
    watches.retain(|k, _| !k.starts_with(&key));
}

fn apply_layout(
    chrome: &WebView,
    chrome_hwnd: Option<isize>,
    content_views: &HashMap<String, WebView>,
    state: &AppState,
    config: &LayoutConfig,
    window: &tao::window::Window,
) {
    apply_layout_inner(chrome, chrome_hwnd, content_views, state, config, window, false);
}

fn apply_layout_inner(
    chrome: &WebView,
    chrome_hwnd: Option<isize>,
    content_views: &HashMap<String, WebView>,
    state: &AppState,
    config: &LayoutConfig,
    window: &tao::window::Window,
    resize_only: bool,
) {
    let layout = AppLayout::calculate(
        layout_size(window, state),
        window.scale_factor(),
        state,
        config,
    );
    // Cut before the page shows or moves, uncut after: it must never cover the sidebar.
    #[cfg(windows)]
    if content_cut_w(state, layout) > 0 {
        sync_content_clip(content_views, state, layout);
    }
    sync_content_views(content_views, state, layout, resize_only);
    #[cfg(windows)]
    sync_content_clip(content_views, state, layout);
    sync_chrome(chrome, chrome_hwnd, state, layout, window);
    #[cfg(windows)]
    if !resize_only {
        sync_content_z_order(content_views, chrome_hwnd, state, true);
    }
    #[cfg(windows)]
    native_inspector::sync_hosted(state, layout, chrome_hwnd);
}

fn action_content_cover(
    action: &TabAction,
    state: &AppState,
    content_views: &HashMap<String, WebView>,
) -> bool {
    let active_missing = state
        .tab_manager
        .active_tab()
        .map(|tab| tab_needs_content(tab, content_views.contains_key(&tab.id)))
        .unwrap_or(false);
    if active_missing {
        return true;
    }
    match action {
        TabAction::Create { tab_id, url } if state.tab_manager.active_tab_id.as_ref() == Some(tab_id) => {
            !url.starts_with("neura://")
        }
        TabAction::ContentNavigate(url) => {
            if url.starts_with("neura://") {
                return false;
            }
            state.tab_manager.active_tab_id.is_some()
        }
        TabAction::ActivateContent { tab_id, .. } => !content_views.contains_key(tab_id),
        TabAction::ReloadContent { tab_id, .. } => {
            state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str())
                && !content_views.contains_key(tab_id)
        }
        TabAction::RebuildContent { tab_id, .. } => {
            state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str())
        }
        _ => state.content_cover_open && active_tab_loading(state),
    }
}

fn tab_needs_content(tab: &crate::browser::tab::Tab, has_view: bool) -> bool {
    !tab.is_neura_page() && tab.legacy.is_none() && !has_view
}

fn find_page_script(query: &str, forward: bool) -> String {
    let q = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".into());
    let f = if forward { "true" } else { "false" };
    format!(
        "(()=>{{const q={};if(!window.__neuraFind)return {{query:q,total:0,index:0}};return window.__neuraFind.run(q,{})}})()",
        q, f
    )
}

fn find_empty_result(query: &str) -> String {
    serde_json::json!({"query":query,"total":0,"index":0}).to_string()
}

fn active_tab_loading(state: &AppState) -> bool {
    state
        .tab_manager
        .active_tab()
        .map(|tab| tab.status == crate::browser::tab::TabStatus::Loading)
        .unwrap_or(false)
}

fn should_clear_stale_cover(
    cover_open: bool,
    active_tab_id: Option<&str>,
    active_loading: bool,
    pending_wake_build: Option<&(String, String)>,
) -> bool {
    let wake_pending = pending_wake_build
        .is_some_and(|(id, _)| active_tab_id == Some(id.as_str()));
    cover_open && !active_loading && !wake_pending
}

fn clear_stale_cover(
    state: &mut AppState,
    chrome: &WebView,
    pending_wake_build: Option<&(String, String)>,
) -> bool {
    if !should_clear_stale_cover(
        state.content_cover_open,
        state.tab_manager.active_tab_id.as_deref(),
        active_tab_loading(state),
        pending_wake_build,
    ) {
        return false;
    }
    state.set_content_cover(chrome, false);
    true
}

fn layout_size(window: &tao::window::Window, state: &AppState) -> PhysicalSize<u32> {
    #[cfg(windows)]
    if state.content_fullscreen {
        use windows::Win32::{
            Foundation::HWND,
            Graphics::Gdi::{
                GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            },
        };
        unsafe {
            let hwnd = HWND(window.hwnd());
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let r = info.rcMonitor;
                return PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            }
        }
    }
    #[cfg(windows)]
    let _ = state;
    #[cfg(not(windows))]
    if state.content_fullscreen || window.fullscreen().is_some() {
        if let Some(monitor) = window.current_monitor() {
            return monitor.size();
        }
    }
    window.inner_size()
}

fn key_pressed(event: &KeyEvent, key: KeyCode) -> bool {
    event.state == ElementState::Pressed && !event.repeat && event.physical_key == key
}

fn update_msg_mods(mods: &AtomicUsize, vk: u32, down: bool) {
    let bit = match vk {
        0x10 | 0xa0 | 0xa1 => MOD_SHIFT,
        0x11 | 0xa2 | 0xa3 => MOD_CTRL,
        0x12 | 0xa4 | 0xa5 => MOD_ALT,
        _ => return,
    };
    if down {
        mods.fetch_or(bit, Ordering::SeqCst);
    } else {
        mods.fetch_and(!bit, Ordering::SeqCst);
    }
}

fn msg_shortcut(vk: u32, mods: usize, repeat: bool) -> usize {
    let ctrl = mods & MOD_CTRL != 0;
    let shift = mods & MOD_SHIFT != 0;
    let alt = mods & MOD_ALT != 0;
    // Holding Ctrl+Tab or Ctrl+Shift+T keeps going, as in other browsers.
    if repeat && !(ctrl && (vk == 0x09 || (shift && vk == 0x54))) {
        return SC_NONE;
    }
    if alt && !ctrl {
        return SC_NONE;
    }
    if ctrl && (matches!(vk, 0x42 | 0x55) || (vk == 0x49 && !shift)) {
        return SC_NONE;
    }
    if ctrl && shift && matches!(vk, 0xbb | 0xbc | 0xbe | 0xe2 | 0xba | 0xdb | 0xdd | 0xbd) {
        return SC_NONE;
    }
    if ctrl {
        return match vk {
            0x49 if shift => SC_DEVTOOLS,
            0x43 if shift => SC_INSPECT,
            0x09 if shift => SC_PREV_TAB,
            0x09 => SC_NEXT_TAB,
            0x54 if shift => SC_REOPEN_TAB,
            0x54 => SC_SPOTLIGHT,
            0x4e if shift => SC_INCOGNITO,
            0x4e => SC_NEW_WINDOW,
            0x57 => SC_CLOSE_TAB,
            0x46 => SC_FIND,
            0x4c => SC_FOCUS_URL,
            0x4b => SC_TAB_SEARCH,
            0x48 if !shift => SC_HISTORY,
            0x4a if !shift => SC_DOWNLOADS,
            0x44 => SC_BOOKMARK,
            0x4f if shift => SC_BOOKMARKS,
            0x41 if shift => SC_AI,
            0xbc if !shift => SC_SETTINGS,
            0x52 if shift => SC_HARD_RELOAD,
            0x52 => SC_RELOAD,
            0x74 | 0xa8 => SC_HARD_RELOAD,
            // Not with Alt: AltGr is Ctrl+Alt and types characters, e.g. `}` on AltGr+0.
            0xbb | 0x6b if !shift && !alt => SC_ZOOM_IN,
            0xbd | 0x6d if !shift && !alt => SC_ZOOM_OUT,
            0x30 | 0x60 if !alt => SC_ZOOM_RESET,
            n @ 0x31..=0x39 if !shift => SC_TAB_1 + (n as usize - 0x31),
            n @ 0x61..=0x69 if !shift => SC_TAB_1 + (n as usize - 0x61),
            _ => SC_NONE,
        };
    }
    match vk {
        // F5 and the keyboard's Browser Refresh key, as in Chromium's accelerator_table.cc.
        0x74 | 0xa8 if shift => SC_HARD_RELOAD,
        0x74 | 0xa8 => SC_RELOAD,
        0x7a => SC_FULLSCREEN,
        0x7b => SC_DEVTOOLS,
        _ => SC_NONE,
    }
}

#[cfg(test)]
mod layout_shortcut_tests {
    use super::*;

    #[test]
    fn background_create_keeps_the_active_cover_unchanged() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut state = AppState::new(conn, config::AppSettings::default(), &root, "test".into(), "test".into());
        let url = "https://example.org".to_owned();
        let tab_id = state.tab_manager.open_link(&url, false).unwrap().id.clone();
        let action = TabAction::Create { tab_id: tab_id.clone(), url };
        let views = HashMap::new();
        assert!(!action_content_cover(&action, &state, &views));
        state.tab_manager.switch_tab(&tab_id);
        assert!(action_content_cover(&action, &state, &views));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn edge_watch_only_arms_for_auto_hide_sidebar_at_window_edge() {
        let root = std::env::temp_dir().join(format!("ventus-edge-{}", uuid::Uuid::new_v4()));
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &root,
            "test".into(),
            "test".into(),
        );
        let config = LayoutConfig {
            sidebar_expanded_w: 240,
            sidebar_collapsed_w: 52,
            ai_sidebar_w: 340,
            min_content_w: 320,
            min_ai_sidebar_w: 280,
            app_sidebar_w: 380,
            app_header_h: 46,
        };
        let size = PhysicalSize::new(1500, 900);
        let watch = EdgeWatch::default();
        let armed = |state: &AppState| {
            sync_edge_watch(&watch, state, AppLayout::calculate(size, 1.5, state, &config));
            watch.enabled.load(Ordering::Relaxed)
        };

        state.settings.appearance.sidebar_mode = config::SidebarMode::Expanded;
        assert!(!armed(&state), "expanded sidebar already shows the tabs");

        state.settings.appearance.sidebar_mode = config::SidebarMode::AutoHide;
        assert!(armed(&state));
        let layout = AppLayout::calculate(size, 1.5, &state, &config);
        assert_eq!(watch.top.load(Ordering::Relaxed), layout.content.y);
        assert_eq!(watch.width.load(Ordering::Relaxed), 8); // 5 css px at 150%

        state.sidebar_auto_hide_open = true;
        state.sidebar_pinned = true;
        assert!(!armed(&state), "pinned sidebar pushes content off the edge");
        state.sidebar_auto_hide_open = false;
        state.sidebar_pinned = false;

        state.content_fullscreen = true;
        assert!(!armed(&state));
        state.content_fullscreen = false;

        state.settings.appearance.tab_layout = config::TabLayout::Horizontal;
        assert!(!armed(&state), "the new tab page keeps the top bar");
        let tab_id = state.tab_manager.active_tab_id.clone().unwrap();
        state
            .tab_manager
            .visit_tab(&tab_id, "https://example.com", "Example");
        assert!(armed(&state), "the top edge opens the hidden top bar");
        assert_eq!(watch.top.load(Ordering::Relaxed), 0);
        assert_eq!(watch.bottom.load(Ordering::Relaxed), 8);
        assert_eq!(watch.width.load(Ordering::Relaxed), i32::MAX);

        state.settings.appearance.sidebar_mode = config::SidebarMode::Expanded;
        assert!(!armed(&state));
    }

    #[test]
    fn auto_hide_top_bar_floats_over_a_full_height_page() {
        let root = std::env::temp_dir().join(format!("ventus-bar-{}", uuid::Uuid::new_v4()));
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &root,
            "test".into(),
            "test".into(),
        );
        let config = LayoutConfig {
            sidebar_expanded_w: 240,
            sidebar_collapsed_w: 52,
            ai_sidebar_w: 340,
            min_content_w: 320,
            min_ai_sidebar_w: 280,
            app_sidebar_w: 380,
            app_header_h: 46,
        };
        let layout =
            |state: &AppState| AppLayout::calculate(PhysicalSize::new(1500, 900), 1.5, state, &config);
        state.settings.appearance.tab_layout = config::TabLayout::Horizontal;
        state.settings.appearance.sidebar_mode = config::SidebarMode::AutoHide;
        assert_eq!(layout(&state).toolbar_h, 126, "the new tab page keeps the bar");

        let tab_id = state.tab_manager.active_tab_id.clone().unwrap();
        state
            .tab_manager
            .visit_tab(&tab_id, "https://example.com", "Example");
        let bar_h = |state: &AppState| {
            let l = layout(state);
            assert_eq!((l.content.y, l.content.height), (0, 900), "peeking never moves the page");
            l.clip_toolbar_h
        };
        assert_eq!(bar_h(&state), 0);
        assert!(!chrome_needs_top(&state));
        state.sidebar_auto_hide_open = true;
        assert_eq!(bar_h(&state), 126);
        assert!(chrome_needs_top(&state), "the open bar lies over the page");

        state.app_sidebar_open = true;
        let solid = layout(&state);
        assert_eq!((solid.toolbar_h, solid.clip_toolbar_h), (126, 126));
        state.app_sidebar_open = false;

        state.settings.appearance.sidebar_mode = config::SidebarMode::Expanded;
        assert_eq!(layout(&state).content.y, 126);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dock_layout_preserves_page_space_and_restores_fullscreen() {
        let root = std::env::temp_dir().join(format!("ventus-dock-{}", uuid::Uuid::new_v4()));
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &root,
            "test".into(),
            "test".into(),
        );
        let tab_id = state.tab_manager.active_tab_id.clone().unwrap();
        let config = LayoutConfig {
            sidebar_expanded_w: 240,
            sidebar_collapsed_w: 52,
            ai_sidebar_w: 340,
            min_content_w: 320,
            min_ai_sidebar_w: 280,
            app_sidebar_w: 380,
            app_header_h: 46,
        };
        state.devtools_tabs.insert(tab_id.clone());
        state.devtools_height = 1600;
        for scale in [1.0, 1.25, 2.0] {
            let size = PhysicalSize::new((1000.0 * scale) as u32, (600.0 * scale) as u32);
            let layout = AppLayout::calculate(size, scale, &state, &config);
            let body = layout.devtools.unwrap();
            let header = layout.devtools_header.unwrap();
            let divider = layout.devtools_divider.unwrap();
            assert!(layout.content.height >= logical_to_physical(140.0, scale));
            assert_eq!(layout.content.y + layout.content.height as i32, divider.y);
            assert_eq!(divider.y + divider.height as i32, header.y);
            assert_eq!(header.y + header.height as i32, body.y);
            assert_eq!(body.y + body.height as i32, size.height as i32);
            assert_eq!(body.width, layout.content.width);
            state.content_fullscreen = true;
            let full = AppLayout::calculate(size, scale, &state, &config);
            assert!(full.devtools.is_none());
            assert_eq!(full.content.height, size.height);
            state.content_fullscreen = false;
        }
        state.devtools_tabs.clear();
        state.settings.appearance.tab_layout = crate::config::TabLayout::Horizontal;
        state.settings.appearance.sidebar_mode = crate::config::SidebarMode::Expanded;
        let closed = AppLayout::calculate(PhysicalSize::new(1000, 600), 1.0, &state, &config);
        assert!(closed.devtools.is_none());
        assert_eq!(closed.content.x, 0);
        assert_eq!(closed.content.width, 1000);
        assert_eq!(closed.content.height, 600 - closed.toolbar_h);

        // Both densities must move the WebView and its chrome clip by the same amount.
        for bookmarks in [false, true] {
            state.settings.appearance.show_bookmarks_bar = bookmarks;
            for compact in [true, false] {
                state.settings.tabs.compact_tabs = compact;
                let layout = AppLayout::calculate(PhysicalSize::new(1250, 750), 1.25, &state, &config);
                let top = (if compact { 62 } else { 84 }) + if bookmarks { 30 } else { 0 };
                let pixels = logical_to_physical(f64::from(top), 1.25);
                assert_eq!(layout.toolbar_h, pixels);
                assert_eq!(layout.content.y, pixels as i32);
                assert_eq!(layout.content.height, 750 - pixels);
            }
        }

        state.settings.tabs.compact_tabs = false;
        state.settings.appearance.show_bookmarks_bar = true;
        state.settings.appearance.bookmarks_bar_new_tab_only = true;
        let nt_layout = AppLayout::calculate(PhysicalSize::new(1000, 600), 1.0, &state, &config);
        assert_eq!(nt_layout.toolbar_h, 114);
        assert_eq!(nt_layout.content.y, 114);
        assert_eq!(nt_layout.content.height, 486);

        state.tab_manager.visit_tab(&tab_id, "https://example.com", "Example");
        let web_layout = AppLayout::calculate(PhysicalSize::new(1000, 600), 1.0, &state, &config);
        assert_eq!(web_layout.toolbar_h, 84);
        assert_eq!(web_layout.content.y, 84);
        assert_eq!(web_layout.content.height, 516);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn devtools_shortcuts_preserve_copy_and_italic() {
        assert_eq!(msg_shortcut(0x49, MOD_CTRL | MOD_SHIFT, false), SC_DEVTOOLS);
        assert_eq!(msg_shortcut(0x43, MOD_CTRL | MOD_SHIFT, false), SC_INSPECT);
        assert_eq!(msg_shortcut(0x7b, 0, false), SC_DEVTOOLS);
        assert_eq!(msg_shortcut(0x49, MOD_CTRL, false), SC_NONE);
        assert_eq!(msg_shortcut(0x43, MOD_CTRL, false), SC_NONE);
        assert_eq!(msg_shortcut(0x49, MOD_CTRL | MOD_SHIFT, true), SC_NONE);
    }

    #[test]
    fn text_editing_shortcuts_pass_through() {
        assert_eq!(msg_shortcut(0x42, MOD_CTRL, false), SC_NONE);
        assert_eq!(msg_shortcut(0x49, MOD_CTRL, false), SC_NONE);
        assert_eq!(msg_shortcut(0x55, MOD_CTRL, false), SC_NONE);
        assert_eq!(msg_shortcut(0xbc, MOD_CTRL | MOD_SHIFT, false), SC_NONE);
        assert_eq!(msg_shortcut(0xbe, MOD_CTRL | MOD_SHIFT, false), SC_NONE);
        assert_eq!(msg_shortcut(0xbb, MOD_CTRL | MOD_SHIFT, false), SC_NONE);
        assert_eq!(msg_shortcut(0xe2, MOD_CTRL | MOD_SHIFT, false), SC_NONE);
        assert_eq!(msg_shortcut(0x6b, MOD_CTRL | MOD_SHIFT, false), SC_NONE);
    }

    #[test]
    fn hard_reload_shortcuts_match_chrome() {
        assert_eq!(msg_shortcut(0x52, MOD_CTRL, false), SC_RELOAD);
        assert_eq!(msg_shortcut(0x74, 0, false), SC_RELOAD);
        assert_eq!(msg_shortcut(0x52, MOD_CTRL | MOD_SHIFT, false), SC_HARD_RELOAD);
        assert_eq!(msg_shortcut(0x74, MOD_SHIFT, false), SC_HARD_RELOAD);
        assert_eq!(msg_shortcut(0x74, MOD_CTRL, false), SC_HARD_RELOAD);
        assert_eq!(msg_shortcut(0x52, MOD_CTRL | MOD_SHIFT, true), SC_NONE);
        assert_eq!(msg_shortcut(0xa8, 0, false), SC_RELOAD);
        assert_eq!(msg_shortcut(0xa8, MOD_SHIFT, false), SC_HARD_RELOAD);
        assert_eq!(msg_shortcut(0xa8, MOD_CTRL, false), SC_HARD_RELOAD);
        assert!(same_document_url("https://a.com/x#top", "https://a.com/x"));
        assert!(same_document_url("https://a.com", "https://a.com/"));
        assert!(!same_document_url("https://a.com/x", "http://a.com/x"));
        assert!(!same_document_url("", "https://a.com/x"));
    }

    #[test]
    fn settings_and_zoom_keep_non_editing_shortcuts() {
        assert_eq!(msg_shortcut(0xbc, MOD_CTRL, false), SC_SETTINGS);
        assert_eq!(msg_shortcut(0xbb, MOD_CTRL, false), SC_ZOOM_IN);
        assert_eq!(msg_shortcut(0x6b, MOD_CTRL, false), SC_ZOOM_IN);
        assert_eq!(msg_shortcut(0xbd, MOD_CTRL, false), SC_ZOOM_OUT);
        assert_eq!(msg_shortcut(0x6d, MOD_CTRL, false), SC_ZOOM_OUT);
    }
}

fn run_shortcut(code: usize, proxy: &tao::event_loop::EventLoopProxy<AppEvent>, state: &AppState) {
    let cmd = match code {
        SC_SPOTLIGHT => Some(ChromeCommand::BeginSpotlight),
        SC_REOPEN_TAB => Some(ChromeCommand::ReopenTab),
        SC_NEW_WINDOW => Some(ChromeCommand::OpenInNewWindow {
            url: "neura://newtab".into(),
        }),
        SC_CLOSE_TAB => state
            .tab_manager
            .active_tab_id
            .clone()
            .map(|id| ChromeCommand::CloseTab { id }),
        SC_FIND => Some(ChromeCommand::OpenFindBar),
        SC_FOCUS_URL => Some(ChromeCommand::FocusAddressBar),
        SC_TAB_SEARCH => Some(ChromeCommand::OpenTabSearch),
        SC_HISTORY => Some(ChromeCommand::OpenHistoryPanel),
        SC_DOWNLOADS => Some(ChromeCommand::OpenDownloadsPanel),
        SC_BOOKMARK => bookmark_shortcut(state),
        SC_BOOKMARKS => Some(ChromeCommand::OpenBookmarks),
        SC_AI => Some(ChromeCommand::ToggleAiSidebar),
        SC_SETTINGS => Some(ChromeCommand::OpenSettings),
        SC_RELOAD => Some(ChromeCommand::Reload),
        SC_HARD_RELOAD => Some(ChromeCommand::HardReload),
        SC_ZOOM_IN => Some(ChromeCommand::ZoomDelta { delta: 0.1, from_tab: None }),
        SC_ZOOM_OUT => Some(ChromeCommand::ZoomDelta { delta: -0.1, from_tab: None }),
        SC_ZOOM_RESET => Some(ChromeCommand::ZoomReset { from_tab: None }),
        SC_BACK => Some(ChromeCommand::Back),
        SC_FORWARD => Some(ChromeCommand::Forward),
        SC_FULLSCREEN => Some(ChromeCommand::ToggleFullscreen),
        SC_DEVTOOLS => Some(ChromeCommand::OpenDevtools),
        SC_INSPECT => Some(ChromeCommand::InspectPicker),
        SC_INCOGNITO => Some(ChromeCommand::OpenIncognito),
        SC_NEXT_TAB => Some(ChromeCommand::SwitchTabOffset { delta: 1 }),
        SC_PREV_TAB => Some(ChromeCommand::SwitchTabOffset { delta: -1 }),
        code if (SC_TAB_1..=SC_TAB_9).contains(&code) => state
            .tab_manager
            .active_workspace_tabs()
            .get(code - SC_TAB_1)
            .map(|tab| ChromeCommand::SwitchTab { id: tab.id.clone() }),
        _ => None,
    };
    if let Some(cmd) = cmd {
        let _ = proxy.send_event(AppEvent::Chrome(cmd));
    }
}

fn bookmark_shortcut(state: &AppState) -> Option<ChromeCommand> {
    let tab = state.tab_manager.active_tab()?;
    let url = tab.url.clone();
    if repositories::is_bookmarked(&state.conn, &url).unwrap_or(false) {
        Some(ChromeCommand::BookmarkRemove { url })
    } else {
        Some(ChromeCommand::BookmarkAdd)
    }
}

fn toggle_window_maximized(window: &tao::window::Window, maxed: &mut bool) {
    set_window_maximized(window, !*maxed, maxed);
}

fn sync_window_maximized(chrome: &WebView, maxed: bool) {
    let _ = chrome.evaluate_script(&format!(
        "window.__neura&&window.__neura.setWindowMaximized({})",
        maxed
    ));
}

#[cfg(windows)]
fn set_window_maximized(window: &tao::window::Window, next: bool, maxed: &mut bool) {
    keep_frameless(window);
    window.set_maximized(next);
    *maxed = next;
    keep_frameless(window);
}

#[cfg(not(windows))]
fn set_window_maximized(window: &tao::window::Window, next: bool, maxed: &mut bool) {
    window.set_maximized(next);
    *maxed = next;
}

#[cfg(windows)]
fn set_fullscreen_z(window: &tao::window::Window, active: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_NOTOPMOST, SWP_NOMOVE, SWP_NOSIZE,
    };
    if active {
        return;
    }
    unsafe {
        let hwnd = HWND(window.hwnd());
        let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
    }
}

#[cfg(not(windows))]
fn set_fullscreen_z(_window: &tao::window::Window, _active: bool) {}

#[cfg(windows)]
fn restore_window(window: &tao::window::Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_RESTORE};
    unsafe {
        let _ = ShowWindow(HWND(window.hwnd()), SW_RESTORE);
    }
}

#[cfg(not(windows))]
fn restore_window(_window: &tao::window::Window) {}

/// Bring the main Ventus window to the foreground without un-maximizing it,
/// even when another application currently owns focus.
#[cfg(windows)]
fn bring_window_to_foreground(window: &tao::window::Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow,
        IsIconic, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_NOTOPMOST,
        HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOW,
    };

    let hwnd = HWND(window.hwnd());
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        let fg = GetForegroundWindow();
        if fg != hwnd {
            let fg_tid = if fg.0 != 0 && !IsHungAppWindow(fg).as_bool() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            if fg_tid != 0 && fg_tid != cur_tid {
                let attached = AttachThreadInput(cur_tid, fg_tid, true).as_bool();
                if attached {
                    let _ = BringWindowToTop(hwnd);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetActiveWindow(hwnd);
                    let _ = AttachThreadInput(cur_tid, fg_tid, false);
                }
            }
        }

        if GetForegroundWindow() != hwnd {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            let _ = SetForegroundWindow(hwnd);
            let _ = BringWindowToTop(hwnd);
        }
    }
}

#[cfg(not(windows))]
fn bring_window_to_foreground(window: &tao::window::Window) {
    window.set_minimized(false);
    window.set_focus();
}

/// Initiate a native Windows resize drag from a JS-side resize handle mousedown.
/// ReleaseCapture() frees any mouse capture (e.g. from the WebView child), then
/// SendMessage(WM_NCLBUTTONDOWN) hands control to the system's resize loop, which
/// tracks the mouse until button-up and resizes the window normally.
#[cfg(windows)]
fn begin_window_resize(hwnd: isize, edge: &str) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
        HTTOPRIGHT, WM_NCLBUTTONDOWN,
    };
    let ht: usize = match edge {
        "left" => HTLEFT as usize,
        "right" => HTRIGHT as usize,
        "top" => HTTOP as usize,
        "bottom" => HTBOTTOM as usize,
        "topleft" => HTTOPLEFT as usize,
        "topright" => HTTOPRIGHT as usize,
        "bottomleft" => HTBOTTOMLEFT as usize,
        "bottomright" => HTBOTTOMRIGHT as usize,
        _ => return,
    };
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(HWND(hwnd), WM_NCLBUTTONDOWN, WPARAM(ht), LPARAM(0));
    }
}

fn keep_frameless(window: &tao::window::Window) {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{
                GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_CAPTION, WS_MAXIMIZEBOX,
                WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
            },
        };

        unsafe {
            let hwnd = HWND(window.hwnd());
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let mut remove = WS_POPUP;
            let mut add = WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
            // On Win11, WS_SYSMENU + WS_CAPTION causes DWM to paint ghost native
            // caption buttons over an extended MARGINS = -1 glass frame even when
            // WM_NCCALCSIZE returns 0; strip WS_SYSMENU only while glass is active.
            if GLASS_ACTIVE.with(|g| g.get()) {
                remove |= WS_SYSMENU;
            } else {
                add |= WS_SYSMENU;
            }
            let next = (style & !(remove.0 as isize)) | (add.0 as isize);
            if next != style {
                let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, next);
                let _ = SetWindowPos(
                    hwnd,
                    HWND(0),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    }
    #[cfg(not(windows))]
    window.set_decorations(false);
}

#[cfg(windows)]
const RESIZE_BORDER_SUBCLASS_ID: usize = 0x5645_4E54;

#[cfg(windows)]
fn nc_resize_hit_test(
    cx: i32,
    cy: i32,
    client: (i32, i32, i32, i32),
    window: (i32, i32, i32, i32),
) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{
        HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    };

    let (cl, ct, cr, cb) = client;
    let (wl, wt, wr, wb) = window;
    if cx < wl || cx >= wr || cy < wt || cy >= wb {
        return None;
    }
    if cx >= cl && cx < cr && cy >= ct && cy < cb {
        return None;
    }

    let corner = (cl - wl).max(12);
    let h = if cx < cl.max(wl + corner) {
        -1
    } else if cx >= cr.min(wr - corner) {
        1
    } else {
        0
    };
    let v = if cy < ct.max(wt + corner) {
        -1
    } else if cy >= cb.min(wb - corner) {
        1
    } else {
        0
    };
    match (h, v) {
        (-1, -1) => Some(HTTOPLEFT),
        (1, -1) => Some(HTTOPRIGHT),
        (0, -1) => Some(HTTOP),
        (-1, 1) => Some(HTBOTTOMLEFT),
        (1, 1) => Some(HTBOTTOMRIGHT),
        (0, 1) => Some(HTBOTTOM),
        (-1, 0) => Some(HTLEFT),
        (1, 0) => Some(HTRIGHT),
        _ => None,
    }
}

#[cfg(windows)]
fn keep_pip_frameless(window: &tao::window::Window) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_CAPTION, WS_MAXIMIZEBOX,
            WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
        },
    };
    unsafe {
        let hwnd = HWND(window.hwnd());
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let remove = WS_POPUP | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
        let add = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU;
        let next = (style & !(remove.0 as isize)) | (add.0 as isize);
        if next != style {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, next);
            let _ = SetWindowPos(
                hwnd,
                HWND(0),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

#[cfg(windows)]
fn monitor_work_area(window: &tao::window::Window) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
    };
    unsafe {
        let monitor = MonitorFromWindow(HWND(window.hwnd()), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcWork;
            return Some((r.left, r.top, r.right, r.bottom));
        }
    }
    None
}

#[cfg(windows)]
struct ResizeSubclassData {
    fullscreen: Arc<AtomicBool>,
    is_main: bool,
}

#[cfg(windows)]
unsafe extern "system" fn resize_border_subclass_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    id: usize,
    ref_data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::{
        Foundation::{COLORREF, LRESULT, RECT},
        Graphics::Gdi::{
            CreateSolidBrush, DeleteObject, FillRect, GetStockObject, BLACK_BRUSH, HBRUSH, HDC,
            HGDIOBJ,
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass},
            WindowsAndMessaging::{
                DefWindowProcW, GetClientRect, GetWindowInfo, IsZoomed, WINDOWINFO, WM_ERASEBKGND,
                WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST,
            },
        },
    };

    let data = (ref_data != 0).then(|| &*(ref_data as *const ResizeSubclassData));
    let fullscreen = data.is_some_and(|d| d.fullscreen.load(Ordering::SeqCst));
    let is_main = data.is_none_or(|d| d.is_main);

    match msg {
        WM_ERASEBKGND => {
            // Paint per-HWND so popup/auth windows calling SetClassLongPtrW never
            // clobber the main window's glass background brush.
            let hdc = HDC(wparam.0 as isize);
            let mut rc = RECT::default();
            if hdc.0 != 0 && GetClientRect(hwnd, &mut rc).is_ok() {
                if is_main && GLASS_ACTIVE.with(|g| g.get()) {
                    let _ = FillRect(hdc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                } else {
                    let color = if MAIN_BG_DARK.with(|d| d.get()) {
                        0x0014_1414
                    } else {
                        0x00f7_f3f2
                    };
                    let brush = CreateSolidBrush(COLORREF(color));
                    let _ = FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
            }
            LRESULT(1)
        }
        WM_NCCALCSIZE => {
            if IsZoomed(hwnd).as_bool() || fullscreen {
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
            if lparam.0 != 0 {
                let rect = lparam.0 as *mut RECT;
                let orig_top = (*rect).top;
                let res = DefWindowProcW(hwnd, msg, wparam, lparam);
                (*rect).top = orig_top;
                return res;
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_NCHITTEST => {
            if !IsZoomed(hwnd).as_bool() && !fullscreen {
                let cx = (lparam.0 as u32 & 0xffff) as i16 as i32;
                let cy = ((lparam.0 as u32 >> 16) & 0xffff) as i16 as i32;
                let mut wi = WINDOWINFO {
                    cbSize: std::mem::size_of::<WINDOWINFO>() as u32,
                    ..Default::default()
                };
                if GetWindowInfo(hwnd, &mut wi).is_ok() {
                    let (c, w) = (wi.rcClient, wi.rcWindow);
                    if let Some(ht) = nc_resize_hit_test(
                        cx,
                        cy,
                        (c.left, c.top, c.right, c.bottom),
                        (w.left, w.top, w.right, w.bottom),
                    ) {
                        return LRESULT(ht as isize);
                    }
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(resize_border_subclass_proc), id);
            if ref_data != 0 {
                drop(Box::from_raw(ref_data as *mut ResizeSubclassData));
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

#[cfg(windows)]
fn install_resize_border_subclass(
    window: &tao::window::Window,
    fullscreen: Arc<AtomicBool>,
    is_main: bool,
) {
    use windows::Win32::{
        Foundation::HWND,
        UI::{
            Shell::SetWindowSubclass,
            WindowsAndMessaging::{
                SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER,
            },
        },
    };

    let hwnd = HWND(window.hwnd());
    let raw = Box::into_raw(Box::new(ResizeSubclassData {
        fullscreen,
        is_main,
    })) as usize;
    unsafe {
        if !SetWindowSubclass(
            hwnd,
            Some(resize_border_subclass_proc),
            RESIZE_BORDER_SUBCLASS_ID,
            raw,
        )
        .as_bool()
        {
            drop(Box::from_raw(raw as *mut ResizeSubclassData));
            return;
        }
        let _ = SetWindowPos(
            hwnd,
            HWND(0),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

#[cfg(windows)]
fn set_dwm_attr<T>(
    window: &tao::window::Window,
    attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE,
    val: T,
) -> bool {
    use windows::Win32::{Foundation::HWND, Graphics::Dwm::DwmSetWindowAttribute};
    unsafe {
        DwmSetWindowAttribute(
            HWND(window.hwnd()),
            attr,
            &val as *const T as *const _,
            std::mem::size_of_val(&val) as u32,
        )
        .is_ok()
    }
}

#[cfg(windows)]
fn set_window_corners(window: &tao::window::Window, rounded: bool) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    };
    set_dwm_attr(
        window,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        if rounded { DWMWCP_ROUND } else { DWMWCP_DONOTROUND },
    );
}

#[cfg(not(windows))]
fn set_window_corners(_window: &tao::window::Window, _rounded: bool) {}

#[cfg(windows)]
fn set_window_shadow(window: &tao::window::Window, enabled: bool) {
    use windows::Win32::{
        Foundation::HWND,
        Graphics::Dwm::DwmExtendFrameIntoClientArea,
        UI::Controls::MARGINS,
    };
    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 0,
        cyBottomHeight: if enabled { 1 } else { 0 },
    };
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(HWND(window.hwnd()), &margins);
    }
}

#[cfg(not(windows))]
fn set_window_shadow(_window: &tao::window::Window, _enabled: bool) {}

#[cfg(windows)]
thread_local! {
    static LAST_BG_BRUSH: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static GLASS_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MAIN_BG_DARK: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static LAST_CHROME_BOUNDS: std::cell::Cell<Option<(isize, u32, u32)>> = const { std::cell::Cell::new(None) };
    static LAST_CHROME_LAYOUT_JS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static LAST_DEVTOOLS_LAYOUT_JS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static LAST_CHROME_CLIP: std::cell::RefCell<Option<ChromeClipCacheKey>> = const { std::cell::RefCell::new(None) };
    static LAST_CONTENT_CLIP: std::cell::RefCell<HashMap<isize, (u32, u32, u32)>> = std::cell::RefCell::new(HashMap::new());
    static LAST_CONTENT_BOUNDS: std::cell::RefCell<HashMap<isize, (i32, i32, i32, i32)>> = std::cell::RefCell::new(HashMap::new());
    static LAST_CONTENT_VISIBLE: std::cell::RefCell<HashMap<isize, bool>> = std::cell::RefCell::new(HashMap::new());
    static LAST_FULLSCREEN_SENT: std::cell::RefCell<HashMap<isize, bool>> = std::cell::RefCell::new(HashMap::new());
}

#[cfg(windows)]
#[derive(PartialEq, Eq)]
struct ChromeClipCacheKey {
    hwnd: isize,
    window_w: u32,
    window_h: u32,
    sidebar_w: u32,
    toolbar_h: u32,
    ai_sidebar_w: u32,
    ai_open: bool,
    overlay_open: bool,
    app_w: u32,
    app_open: bool,
    app_header_h: u32,
    app_body_chrome_owned: bool,
    floating_rects: Vec<(i32, i32, i32, i32, i32, bool)>,
}

fn reset_chrome_layout_caches() {
    #[cfg(windows)]
    {
        LAST_CHROME_BOUNDS.with(|c| c.set(None));
        LAST_CHROME_LAYOUT_JS.with(|c| c.borrow_mut().clear());
        LAST_DEVTOOLS_LAYOUT_JS.with(|c| c.borrow_mut().clear());
        LAST_CHROME_CLIP.with(|c| *c.borrow_mut() = None);
    }
}

fn clear_content_hwnd_caches(hwnd: isize) {
    #[cfg(windows)]
    {
        LAST_CONTENT_CLIP.with(|c| c.borrow_mut().remove(&hwnd));
        LAST_CONTENT_BOUNDS.with(|c| c.borrow_mut().remove(&hwnd));
        LAST_CONTENT_VISIBLE.with(|c| c.borrow_mut().remove(&hwnd));
        LAST_FULLSCREEN_SENT.with(|c| c.borrow_mut().remove(&hwnd));
    }
    #[cfg(not(windows))]
    let _ = hwnd;
}

fn clear_all_content_visibility_cache() {
    #[cfg(windows)]
    {
        LAST_CONTENT_VISIBLE.with(|c| c.borrow_mut().clear());
    }
}

#[cfg(windows)]
fn theme_is_dark(theme: WebViewTheme) -> bool {
    match theme {
        WebViewTheme::Dark => true,
        WebViewTheme::Light => false,
        _ => crate::utils::sysinfo::os_prefers_dark(),
    }
}

#[cfg(windows)]
fn set_window_theme(window: &tao::window::Window, theme: WebViewTheme) {
    use windows::Win32::{
        Foundation::{BOOL, COLORREF, HWND},
        Graphics::{
            Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE,
            Gdi::{CreateSolidBrush, DeleteObject, InvalidateRect, HGDIOBJ},
        },
        UI::WindowsAndMessaging::{SetClassLongPtrW, GET_CLASS_LONG_INDEX},
    };
    let dark = theme_is_dark(theme);
    set_dwm_attr(window, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL::from(dark));
    let color = if dark { 0x0014_1414 } else { 0x00f7_f3f2 };
    unsafe {
        let hwnd = HWND(window.hwnd());
        let brush = CreateSolidBrush(COLORREF(color));
        SetClassLongPtrW(hwnd, GET_CLASS_LONG_INDEX(-10i32), brush.0 as isize);
        LAST_BG_BRUSH.with(|prev| {
            let old = prev.replace(brush.0 as isize);
            if old != 0 && old != brush.0 as isize {
                let _ = DeleteObject(HGDIOBJ(old));
            }
        });
        let _ = InvalidateRect(hwnd, None, true);
    }
}

#[cfg(not(windows))]
fn set_window_theme(_window: &tao::window::Window, _theme: WebViewTheme) {}

#[cfg(windows)]
fn set_window_surface(
    window: &tao::window::Window,
    theme: WebViewTheme,
    glass: bool,
    fullscreen: bool,
) -> bool {
    use windows::Win32::{
        Foundation::{BOOL, HWND},
        Graphics::{
            Dwm::{
                DwmExtendFrameIntoClientArea, DWMWA_SYSTEMBACKDROP_TYPE,
                DWMWA_USE_IMMERSIVE_DARK_MODE, DWMSBT_NONE, DWMSBT_TABBEDWINDOW,
                DWMSBT_TRANSIENTWINDOW,
            },
            Gdi::InvalidateRect,
        },
        UI::Controls::MARGINS,
    };
    let dark = theme_is_dark(theme);
    MAIN_BG_DARK.with(|d| d.set(dark));
    set_dwm_attr(window, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL::from(dark));
    let hwnd = HWND(window.hwnd());
    if glass && !fullscreen {
        let applied = [DWMSBT_TRANSIENTWINDOW, DWMSBT_TABBEDWINDOW]
            .into_iter()
            .any(|backdrop| set_dwm_attr(window, DWMWA_SYSTEMBACKDROP_TYPE, backdrop));
        if applied {
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            unsafe {
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                let _ = InvalidateRect(hwnd, None, true);
            }
            GLASS_ACTIVE.with(|g| g.set(true));
            keep_frameless(window);
            return true;
        }
    }
    GLASS_ACTIVE.with(|g| g.set(false));
    keep_frameless(window);
    set_dwm_attr(window, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE);
    set_window_shadow(window, !fullscreen);
    unsafe {
        let _ = InvalidateRect(hwnd, None, true);
    }
    false
}

#[cfg(not(windows))]
fn set_window_surface(
    _window: &tao::window::Window,
    _theme: WebViewTheme,
    _glass: bool,
    _fullscreen: bool,
) -> bool {
    false
}

/// Makes the chrome see-through for glass. Windows 7 compatibility mode, or "Opaque chrome" in
/// debug builds, creates it solid, which hides the backdrop behind it.
#[cfg(windows)]
fn clear_chrome_background(chrome: &WebView) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller2, COREWEBVIEW2_COLOR,
    };
    use wv2core::Interface;

    let clear = COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 };
    let result = unsafe {
        chrome
            .controller()
            .cast::<ICoreWebView2Controller2>()
            .and_then(|controller| controller.SetDefaultBackgroundColor(clear))
    };
    if let Err(error) = result {
        tracing::warn!(target: "ventus::layout", %error, "could not make the chrome transparent for glass");
    }
}

/// Whether an Incognito window must stay out of screenshots and recordings.
#[cfg(windows)]
fn incognito_capture_blocked(state: &AppState) -> bool {
    !(state.settings.dev.enabled && state.settings.dev.allow_incognito_screenshot)
}

/// Prevent the window from appearing in screenshots/screen-recordings when in incognito mode.
/// Uses WDA_EXCLUDEFROMCAPTURE (Windows 10 2004+). Silently no-ops on older builds.
#[cfg(windows)]
fn set_screenshot_protection(hwnd_val: isize, protect: bool) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetWindowDisplayAffinity, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
        },
    };
    unsafe {
        let hwnd = HWND(hwnd_val);
        let affinity = if protect {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        let mut current = 0;
        if GetWindowDisplayAffinity(hwnd, &mut current).is_ok() && current == affinity.0 {
            return;
        }
        let _ = SetWindowDisplayAffinity(hwnd, affinity);
    }
}

#[cfg(windows)]
fn clamp_window_to_work_area(window: &tao::window::Window) {
    use windows::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        UI::WindowsAndMessaging::{GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER},
    };

    unsafe {
        let hwnd = HWND(window.hwnd());
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);

        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }

        let work = info.rcWork;
        let max_w = work.right - work.left;
        let max_h = work.bottom - work.top;
        let old_w = rect.right - rect.left;
        let old_h = rect.bottom - rect.top;
        let bad_size = old_w >= max_w || old_h >= max_h;
        let w = if bad_size {
            1280.min(max_w).max(800)
        } else {
            old_w.min(max_w).max(800)
        };
        let h = if bad_size {
            800.min(max_h).max(500)
        } else {
            old_h.min(max_h).max(500)
        };
        let mut x = if bad_size {
            work.left + (max_w - w) / 2
        } else {
            rect.left
        };
        let mut y = if bad_size {
            work.top + (max_h - h) / 2
        } else {
            rect.top
        };

        if x + w > work.right {
            x = work.right - w;
        }
        if y + h > work.bottom {
            y = work.bottom - h;
        }
        if x < work.left {
            x = work.left;
        }
        if y < work.top {
            y = work.top;
        }

        if x == rect.left && y == rect.top && w == old_w && h == old_h {
            return;
        }

        let _ = SetWindowPos(hwnd, HWND(0), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

#[cfg(not(windows))]
fn clamp_window_to_work_area(_window: &tao::window::Window) {}

fn sync_content_views(
    content_views: &HashMap<String, WebView>,
    state: &AppState,
    layout: AppLayout,
    resize_only: bool,
) {
    if state.minimized {
        let low_memory = state.settings.performance.memory_saver_enabled;
        let now_ms = chrono::Utc::now().timestamp_millis();
        for (id, wv) in content_views {
            set_content_visible_cached(wv, false);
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
        return;
    }
    let active_id = state.tab_manager.active_tab_id.as_deref().unwrap_or("");
    let active_is_neura_page = state
        .tab_manager
        .active_tab()
        .map(|tab| tab.is_neura_page())
        .unwrap_or(false);

    if !active_is_neura_page {
        if let Some(wv) = content_views.get(active_id) {
            set_content_bounds(wv, layout.content);
            if !resize_only {
                set_content_memory_normal(wv);
                set_content_visible_cached(wv, true);
                sync_content_fullscreen_flag(wv, state.content_fullscreen);
            }
        }
    }

    if resize_only {
        return;
    }

    let held = state.held_content_id_for_sync();
    for (id, wv) in content_views {
        if (id == active_id && !active_is_neura_page) || held == Some(id.as_str()) {
            continue;
        }
        set_content_visible_cached(wv, false);
    }
}

fn set_content_visible_cached(wv: &WebView, visible: bool) {
    #[cfg(windows)]
    if let Some(hwnd) = webview_hwnd(wv) {
        let unchanged = LAST_CONTENT_VISIBLE.with(|c| c.borrow().get(&hwnd).copied() == Some(visible));
        if unchanged {
            return;
        }
        if wv.set_visible(visible).is_ok() {
            LAST_CONTENT_VISIBLE.with(|c| {
                c.borrow_mut().insert(hwnd, visible);
            });
        }
        return;
    }
    let _ = wv.set_visible(visible);
}

fn sync_content_fullscreen_flag(wv: &WebView, fullscreen: bool) {
    // Always re-apply `true` when content_fullscreen is active so navigations/reloads inside F11
    // (which start with `window.__neuraContentFullscreen === undefined`) never lose Escape exit.
    #[cfg(windows)]
    if let Some(hwnd) = webview_hwnd(wv) {
        if !fullscreen {
            let unchanged =
                LAST_FULLSCREEN_SENT.with(|c| c.borrow().get(&hwnd).copied() == Some(false));
            if unchanged {
                return;
            }
        }
        LAST_FULLSCREEN_SENT.with(|c| {
            c.borrow_mut().insert(hwnd, fullscreen);
        });
    }
    let js = if fullscreen {
        "window.__neuraContentFullscreen=true"
    } else {
        "window.__neuraContentFullscreen=false"
    };
    eval_page(wv, js);
}

fn set_content_bounds(wv: &WebView, rect: Rect) {
    #[cfg(windows)]
    if set_content_bounds_win(wv, rect, false).is_ok() {
        return;
    }

    let _ = wv.set_bounds(rect);
}

#[cfg(windows)]
fn set_content_bounds_win(wv: &WebView, rect: Rect, force: bool) -> anyhow::Result<()> {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER},
    };
    use wv2win::Win32::Foundation::RECT;

    let width = rect.width.max(1) as i32;
    let height = rect.height.max(1) as i32;
    unsafe {
        let Some(hwnd) = webview_hwnd(wv) else {
            anyhow::bail!("missing webview hwnd");
        };
        let key = (rect.x, rect.y, width, height);
        if !force
            && LAST_CONTENT_BOUNDS.with(|c| c.borrow().get(&hwnd).copied() == Some(key))
        {
            return Ok(());
        }
        wv.controller().SetBounds(RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        })?;
        SetWindowPos(
            HWND(hwnd),
            HWND(0),
            rect.x,
            rect.y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )?;
        let _ = wv.controller().NotifyParentWindowPositionChanged();
        LAST_CONTENT_BOUNDS.with(|c| {
            c.borrow_mut().insert(hwnd, key);
        });
    }
    Ok(())
}

fn sync_chrome(
    chrome: &WebView,
    chrome_hwnd: Option<isize>,
    state: &AppState,
    layout: AppLayout,
    window: &tao::window::Window,
) {
    let bounds_changed = {
        #[cfg(windows)]
        {
            let key = (chrome_hwnd.unwrap_or(0), layout.window_w, layout.window_h);
            LAST_CHROME_BOUNDS.with(|c| c.replace(Some(key)) != Some(key))
        }
        #[cfg(not(windows))]
        {
            true
        }
    };
    if bounds_changed {
        let _ = chrome.set_bounds(Rect {
            x: 0,
            y: 0,
            width: layout.window_w,
            height: layout.window_h,
        });
        #[cfg(windows)]
        if let Some(hwnd) = chrome_hwnd {
            move_child_window(hwnd, 0, 0, layout.window_w, layout.window_h);
        }
    }
    let layout_js = format!(
        "window.__neura&&window.__neura.setLayout({:.3},{:.3},{:.3},{:.3},{},{},{:.3},{})",
        layout.sidebar_css_w,
        layout.toolbar_css_h,
        layout.ai_css_w,
        layout.app_css_w,
        layout.rows.tabs,
        layout.rows.toolbar,
        layout.sidebar_target_css_w,
        !state.content_fullscreen
            && state.sidebar_clip_w_override.is_some()
            && !matches!(state.settings.appearance.sidebar_mode, config::SidebarMode::AutoHide)
    );
    let send_layout_js = {
        #[cfg(windows)]
        {
            LAST_CHROME_LAYOUT_JS.with(|c| {
                let mut prev = c.borrow_mut();
                if *prev == layout_js {
                    false
                } else {
                    *prev = layout_js.clone();
                    true
                }
            })
        }
        #[cfg(not(windows))]
        {
            true
        }
    };
    if send_layout_js {
        let _ = chrome.evaluate_script(&layout_js);
    }
    sync_devtools_layout(chrome, layout);
    sync_chrome_clip(chrome_hwnd, state, layout, window);
}

fn sync_devtools_layout(chrome: &WebView, layout: AppLayout) {
    let dock_str = match layout.devtools_header {
        Some(rect) => format!(
            "{{\"x\":{},\"y\":{},\"width\":{},\"dividerY\":{},\"bottom\":{}}}",
            rect.x as f64 / layout.scale_factor,
            rect.y as f64 / layout.scale_factor,
            rect.width as f64 / layout.scale_factor,
            layout.devtools_divider.unwrap().y as f64 / layout.scale_factor,
            (layout.devtools.unwrap().y as f64 + layout.devtools.unwrap().height as f64)
                / layout.scale_factor,
        ),
        None => "null".to_string(),
    };
    let send_devtools_js = {
        #[cfg(windows)]
        {
            LAST_DEVTOOLS_LAYOUT_JS.with(|c| {
                let mut prev = c.borrow_mut();
                if *prev == dock_str {
                    false
                } else {
                    *prev = dock_str.clone();
                    true
                }
            })
        }
        #[cfg(not(windows))]
        {
            true
        }
    };
    if send_devtools_js {
        let _ = chrome.evaluate_script(&format!(
            "window.__neura&&window.__neura.setDevtoolsLayout({})",
            dock_str
        ));
    }
}

fn sync_chrome_clip(
    chrome_hwnd: Option<isize>,
    state: &AppState,
    layout: AppLayout,
    window: &tao::window::Window,
) {
    #[cfg(windows)]
    if let Some(hwnd) = chrome_hwnd {
        let mut floating_rects = Vec::with_capacity(state.suggestion_overlay_rects.len() + 2);
        let mut popup_rects = Vec::new();
        for (owner, rect) in &state.suggestion_overlay_rects {
            // The chrome WebView clears its overlay asynchronously. Exclude
            // old media hit regions from the very first fullscreen layout.
            if state.content_fullscreen && matches!(owner.as_str(), "media-download" | "media-notice") {
                continue;
            }
            let mut physical = rect.to_physical(layout.scale_factor);
            // The media control gets the smooth edge but no floating menu shadow.
            physical.shadow = owner != "media-download";
            floating_rects.push(physical);
            popup_rects.push(physical);
        }
        floating_rects.extend(layout.devtools_header.map(|rect| PhysicalClipRect {
            x: rect.x,
            y: rect.y,
            width: rect.width as i32,
            height: rect.height as i32,
            radius: 0,
            flat_top: false,
            border_rgb: None,
            corner_alpha: 255,
            shadow: false,
        }));
        floating_rects.extend(layout.devtools_divider.map(|rect| PhysicalClipRect {
            x: rect.x,
            y: rect.y,
            width: rect.width as i32,
            height: rect.height as i32,
            radius: 0,
            flat_top: false,
            border_rgb: None,
            corner_alpha: 255,
            shadow: false,
        }));
        let overlay_open = chrome_owns_content(state);
        set_chrome_clip_region(
            hwnd,
            layout.window_w,
            layout.window_h,
            layout.clip_sidebar_w,
            layout.clip_toolbar_h,
            layout.ai_w,
            state.ai_sidebar_open,
            overlay_open,
            &floating_rects,
            layout.app_w,
            state.app_sidebar_open,
            layout.app_header_h,
            layout.app_body_chrome_owned,
        );
        let owner_hwnd = window.hwnd() as isize;
        let is_dark = match state.settings.appearance.theme {
            config::Theme::Dark => true,
            config::Theme::Light => false,
            config::Theme::System => window.theme() == tao::window::Theme::Dark,
        };
        let has_full_window_overlay = popup_rects.iter().any(|r| {
            r.width >= layout.window_w as i32 - 4 && r.height >= layout.window_h as i32 - 4
        });
        if state.minimized || overlay_open || has_full_window_overlay {
            hide_popup_shadow();
        } else {
            let shadow_rects: Vec<PhysicalClipRect> = popup_rects
                .into_iter()
                .filter(|r| r.width > 0 && r.height > 0)
                .collect();
            sync_popup_shadow(
                owner_hwnd,
                &shadow_rects,
                layout.scale_factor,
                is_dark,
                layout.window_w as i32,
                layout.window_h as i32,
            );
        }
    }

    #[cfg(not(windows))]
    let _ = (chrome_hwnd, state, layout, window);
}

#[cfg(windows)]
fn sync_content_z_order(
    content_views: &HashMap<String, WebView>,
    chrome_hwnd: Option<isize>,
    state: &AppState,
    repaint: bool,
) {
    if chrome_needs_top(state) {
        if let Some(chrome) = chrome_hwnd {
            bring_hwnd_to_top(chrome);
        }
        return;
    }

    let Some(id) = state.tab_manager.active_tab_id.as_deref() else {
        return;
    };
    let Some(wv) = content_views.get(id) else {
        return;
    };
    let Some(hwnd) = webview_hwnd(wv) else {
        return;
    };
    bring_hwnd_to_top(hwnd);
    if repaint {
        repaint_content_webview(hwnd);
    }
}

fn chrome_owns_content(state: &AppState) -> bool {
    state.chrome_overlay_open
        || state.spotlight_open
        || state.content_cover_open
        || state
            .tab_manager
            .active_tab()
            .map(|tab| tab.is_neura_page())
            .unwrap_or(false)
}

fn chrome_needs_top(state: &AppState) -> bool {
    let has_overlay = state.suggestion_overlay_rects.keys().any(|owner| {
        !(state.content_fullscreen && matches!(owner.as_str(), "media-download" | "media-notice"))
    });
    chrome_owns_content(state)
        || has_overlay
        || state.ai_sidebar_open
        || state.app_sidebar_open
        || state.sidebar_floats()
}

#[cfg(windows)]
fn sync_content_clip(
    content_views: &HashMap<String, WebView>,
    state: &AppState,
    layout: AppLayout,
) {
    let hwnd_of = |id: &str| content_views.get(id).and_then(webview_hwnd);
    if let Some(hwnd) = state.tab_manager.active_tab_id.as_deref().and_then(hwnd_of) {
        let cut = content_cut_w(state, layout);
        set_content_clip_region(hwnd, layout.content.width, layout.content.height, cut);
    }
    // The page still showing under a new tab has lost its strip. It keeps its own bounds: a new
    // tab can have a bookmarks bar that the page had not.
    if let Some(hwnd) = state.held_content_id_for_sync().and_then(hwnd_of) {
        let bounds = LAST_CONTENT_BOUNDS.with(|c| c.borrow().get(&hwnd).copied());
        if let Some((_, _, width, height)) = bounds {
            let cut = sidebar_cut_w(state, layout);
            set_content_clip_region(hwnd, width as u32, height as u32, cut);
        }
    }
}

#[cfg(windows)]
fn content_cut_w(state: &AppState, layout: AppLayout) -> u32 {
    if GLASS_ACTIVE.with(|g| g.get()) && state.content_cover_open {
        return layout.content.width.max(1);
    }
    sidebar_cut_w(state, layout)
}

/// How much of the page the floating sidebar covers and has to be cut away. Only while a website
/// that should blur itself there does not: until then its text would show through the glass.
fn sidebar_cut_w(state: &AppState, layout: AppLayout) -> u32 {
    let blurs = match &state.sidebar_frost {
        Some((id, ready)) => *ready && state.tab_manager.active_tab_id.as_ref() == Some(id),
        // Not asked yet: the sidebar still carries its own picture of the page.
        None => true,
    };
    if blurs || !state.sidebar_floats() || !GLASS_ACTIVE.with(|g| g.get()) {
        return 0;
    }
    let left = layout.content.x.max(0) as u32;
    layout
        .clip_sidebar_w
        .saturating_sub(left)
        .min(layout.content.width)
}

/// The auto-hide hot zone, shared with the edge watch thread: the window's left edge for the
/// sidebar, or its top edge for the top bar of horizontal tabs.
#[derive(Default)]
struct EdgeWatch {
    enabled: AtomicBool,
    /// Top of the zone (the content top), in physical pixels from the window's client top.
    top: AtomicI32,
    /// Bottom of the zone, in the same pixels.
    bottom: AtomicI32,
    /// Width of the zone, in physical pixels.
    width: AtomicI32,
    /// The top bar is open over the page.
    bar_open: AtomicBool,
    /// The watch thread, parked while the zone is off.
    thread: std::sync::OnceLock<std::thread::Thread>,
}

fn sync_edge_watch(watch: &EdgeWatch, state: &AppState, layout: AppLayout) {
    let bar = state.top_bar_auto_hides();
    let sidebar = matches!(
        state.settings.appearance.sidebar_mode,
        crate::config::SidebarMode::AutoHide
    ) && matches!(
        state.settings.appearance.tab_layout,
        crate::config::TabLayout::Vertical
    ) && layout.content.x <= 0;
    let enabled = !state.minimized
        && !state.content_fullscreen
        && !state.sidebar_pinned
        && (bar || sidebar);
    let edge = (5.0 * layout.scale_factor).round() as i32;
    let (width, bottom) = if bar { (i32::MAX, edge) } else { (edge, i32::MAX) };
    watch.top.store(layout.content.y, Ordering::Relaxed);
    watch.bottom.store(bottom, Ordering::Relaxed);
    watch.width.store(width, Ordering::Relaxed);
    watch.bar_open.store(bar && state.sidebar_auto_hide_open, Ordering::Relaxed);
    let was_enabled = watch.enabled.swap(enabled, Ordering::Relaxed);
    if enabled && !was_enabled {
        if let Some(thread) = watch.thread.get() {
            thread.unpark();
        }
    }
}

/// Opens the auto-hide sidebar or top bar when the cursor reaches its window edge. Web pages run
/// in WebView2's own process, so no mouse message for them reaches this one, and a page
/// script can't help while the page is blank, loading or crashed. So the cursor is polled.
#[cfg(windows)]
fn spawn_edge_watch(
    hwnd: isize,
    chrome_hwnd: Option<isize>,
    watch: Arc<EdgeWatch>,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
) {
    let spawned = std::thread::Builder::new()
        .name("edge-watch".into())
        .spawn(move || {
            use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetForegroundWindow};
            let _ = watch.thread.set(std::thread::current());
            let mut inside = false;
            let mut closed_at = std::time::Instant::now();
            loop {
                if !watch.enabled.load(Ordering::Relaxed) {
                    // Off (other sidebar mode, pinned, fullscreen, minimized): sleep until
                    // sync_edge_watch turns it back on. Unpark wakes this even if it lands
                    // before park, and a spurious wake just loops back here.
                    inside = false;
                    std::thread::park();
                    continue;
                }
                let now_inside = cursor_in_edge_zone(hwnd, &watch);
                if now_inside && !inside && proxy.send_event(AppEvent::WindowEdgePeek).is_err() {
                    return; // event loop is gone
                }
                inside = now_inside;
                // Pages report the cursor too, but a PDF, an embedded frame or a hung page can't.
                if watch.bar_open.load(Ordering::Relaxed)
                    && closed_at.elapsed() >= Duration::from_millis(300)
                    && chrome_hwnd.is_some_and(|chrome| cursor_on_page(hwnd, chrome))
                {
                    closed_at = std::time::Instant::now();
                    let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::SidebarAutoClose));
                }
                // ponytail: cursor poll, a few syscalls per tick. A global mouse hook would be
                // event-driven but routes every mouse move on the PC through Ventus. Behind
                // other apps the edge still works on hover, just checked less often.
                let foreground = unsafe { GetForegroundWindow() } == HWND(hwnd);
                std::thread::sleep(Duration::from_millis(if foreground { 40 } else { 150 }));
            }
        });
    if let Err(e) = spawned {
        tracing::error!("edge watch thread: {}", e);
    }
}

/// Whether the cursor is on the page. The clip region of the UI counts, so its own parts do not.
#[cfg(windows)]
fn cursor_on_page(hwnd: isize, chrome: isize) -> bool {
    use windows::Win32::{
        Foundation::{HWND, POINT},
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON},
            WindowsAndMessaging::{GetAncestor, GetCursorPos, IsChild, WindowFromPoint, GA_ROOT},
        },
    };
    let mut pt = POINT::default();
    unsafe {
        // A held button is a drag out of the bar.
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let at = WindowFromPoint(pt);
        GetAncestor(at, GA_ROOT) == HWND(hwnd)
            && at != HWND(hwnd)
            && at != HWND(chrome)
            && !IsChild(HWND(chrome), at).as_bool()
    }
}

#[cfg(windows)]
fn cursor_in_edge_zone(hwnd: isize, watch: &EdgeWatch) -> bool {
    use windows::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::ScreenToClient,
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
            WindowsAndMessaging::{
                GetAncestor, GetClientRect, GetCursorPos, WindowFromPoint, GA_ROOT,
            },
        },
    };
    let hwnd = HWND(hwnd);
    unsafe {
        // A held button is a text selection or a drag. Link drags have their own
        // dwell-to-open in the page script.
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0
        {
            return false;
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        // Another window on top of Ventus at that point owns the cursor.
        if GetAncestor(WindowFromPoint(pt), GA_ROOT) != hwnd {
            return false;
        }
        let mut client = RECT::default();
        if !ScreenToClient(hwnd, &mut pt).as_bool() || GetClientRect(hwnd, &mut client).is_err()
        {
            return false;
        }
        pt.x >= 0
            && pt.x < watch.width.load(Ordering::Relaxed)
            && pt.y >= watch.top.load(Ordering::Relaxed)
            && pt.y < client.bottom.min(watch.bottom.load(Ordering::Relaxed))
    }
}

#[cfg(windows)]
fn bring_hwnd_to_top(hwnd: isize) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE,
        },
    };
    unsafe {
        // SWP_NOREDRAW: suppress GDI WM_ERASEBKGND/WM_PAINT during Z-order change.
        // WebView2 uses DirectComposition for rendering and updates independently, so
        // GDI repaints are not needed and only cause a black flash before DComp composites.
        let _ = SetWindowPos(
            HWND(hwnd),
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
        );
    }
}

#[cfg(windows)]
fn move_child_window(hwnd: isize, x: i32, y: i32, width: u32, height: u32) {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::MoveWindow};

    unsafe {
        // bRepaint=false: WebView2 uses DirectComposition and repaints itself via DComp,
        // not GDI WM_PAINT. Forcing GDI repaint here fires before SetWindowRgn updates
        // the clip region, causing chrome's opaque background to briefly cover content.
        let _ = MoveWindow(
            HWND(hwnd),
            x,
            y,
            width.max(1) as i32,
            height.max(1) as i32,
            false,
        );
    }
}

#[cfg(windows)]
fn webview_hwnd(wv: &WebView) -> Option<isize> {
    unsafe {
        let mut hwnd = std::mem::MaybeUninit::uninit();
        wv.controller().ParentWindow(hwnd.as_mut_ptr()).ok()?;
        let hwnd = hwnd.assume_init();
        if hwnd.0 == 0 {
            None
        } else {
            Some(hwnd.0 as isize)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PhysicalClipRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    radius: i32,
    flat_top: bool,
    border_rgb: Option<u32>,
    corner_alpha: u8,
    shadow: bool,
}

impl app::ChromeClipRect {
    fn to_physical(self, scale_factor: f64) -> PhysicalClipRect {
        // Snap strictly inward so SetWindowRgn never includes 1px of transparent
        // chrome HWND outside the popup's painted border (which composites as black).
        // EPS keeps float error from shaving a pixel off edges already on the grid.
        const EPS: f64 = 1e-3;
        let left = (self.x * scale_factor - EPS).ceil().max(0.0) as i32;
        let top = (self.y * scale_factor - EPS).ceil().max(0.0) as i32;
        let right = ((self.x + self.width) * scale_factor + EPS)
            .floor()
            .max((left + 1) as f64) as i32;
        let bottom = ((self.y + self.height) * scale_factor + EPS)
            .floor()
            .max((top + 1) as f64) as i32;
        PhysicalClipRect {
            x: left,
            y: top,
            width: (right - left).max(1),
            height: (bottom - top).max(1),
            radius: (self.radius * scale_factor).floor().max(0.0) as i32,
            flat_top: self.flat_top,
            border_rgb: self.border_rgb,
            corner_alpha: self.corner_alpha,
            shadow: true,
        }
    }
}

#[cfg(windows)]
#[derive(Clone, PartialEq, Eq)]
struct PopupShadowBitmapKey {
    rel_rects: Vec<PhysicalClipRect>,
    is_dark: bool,
    scale_bits: u64,
    bmp_w: i32,
    bmp_h: i32,
}

#[cfg(windows)]
struct PopupShadowState {
    owner_hwnd: isize,
    hwnd: isize,
    visible: bool,
    client_x: i32,
    client_y: i32,
    screen_x: i32,
    screen_y: i32,
    last_bitmap: Option<PopupShadowBitmapKey>,
}

#[cfg(windows)]
thread_local! {
    static POPUP_SHADOW: std::cell::RefCell<Option<PopupShadowState>> =
        std::cell::RefCell::new(None);
}

#[cfg(any(windows, test))]
#[inline(always)]
fn rounded_rect_sdf_parts(
    fx: f32,
    fy: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    r: f32,
    flat_top: bool,
) -> (f32, f32, f32, bool) {
    let hx = (right - left) * 0.5;
    let hy = (bottom - top) * 0.5;
    let cx = left + hx;
    let cy = top + hy;
    let top_half = fy < cy;
    let r_eff = if flat_top && top_half {
        0.0
    } else {
        r.min(hx).min(hy).max(0.0)
    };
    let qx = (fx - cx).abs() - (hx - r_eff);
    let qy = (fy - cy).abs() - (hy - r_eff);
    let outside = if qx > 0.0 && qy > 0.0 {
        (qx * qx + qy * qy).sqrt()
    } else {
        qx.max(qy).max(0.0)
    };
    let d = outside + qx.max(qy).min(0.0) - r_eff;
    (d, qx, qy, top_half)
}

#[cfg(any(windows, test))]
const CLIP_SDF_THRESHOLD: f32 = -0.5 + 1e-4;

/// Builds exact horizontal scanline rectangles `(x0, y0, x1, y1)` whose pixel centers
/// satisfy `rounded_rect_sdf_parts(px + 0.5, py + 0.5, ...).0 <= CLIP_SDF_THRESHOLD`.
/// Keeping the 1-bit GDI clip strictly at `d <= -0.5` ensures every straight edge stays
/// pixel-exact while no jagged corner pixel ever leaks past the smooth SDF border seam.
#[cfg(any(windows, test))]
fn rounded_rect_scanlines(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    flat_top: bool,
) -> Vec<(i32, i32, i32, i32)> {
    let w = right - left;
    let h = bottom - top;
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let r = radius.min(w / 2).min(h / 2);
    if r <= 0 {
        return vec![(left, top, right, bottom)];
    }

    let rad = r as f32;
    let r_thresh = (rad + CLIP_SDF_THRESHOLD).max(0.0);
    let r_thresh_sq = r_thresh * r_thresh;
    let top_cap_end = if flat_top { top } else { (top + r).min(bottom) };
    let bot_cap_start = (bottom - r).max(top_cap_end);

    let mut rects: Vec<(i32, i32, i32, i32)> = Vec::with_capacity((r as usize) * 2 + 2);
    let cap_span = |dy: f32| -> (i32, i32) {
        if dy > r_thresh {
            return (left, left);
        }
        let max_dx = (r_thresh_sq - dy * dy).max(0.0).sqrt();
        let x0 = ((left as f32 + rad - max_dx - 0.5).ceil() as i32).clamp(left, right);
        let x1 = ((right as f32 - rad + max_dx + 0.5).floor() as i32).clamp(x0, right);
        (x0, x1)
    };

    for py in top..top_cap_end {
        let dy = (top as f32 + rad) - (py as f32 + 0.5);
        let (x0, x1) = cap_span(dy);
        if x1 > x0 {
            rects.push((x0, py, x1, py + 1));
        }
    }

    if bot_cap_start > top_cap_end {
        rects.push((left, top_cap_end, right, bot_cap_start));
    }

    for py in bot_cap_start..bottom {
        let dy = (py as f32 + 0.5) - (bottom as f32 - rad);
        let (x0, x1) = cap_span(dy);
        if x1 > x0 {
            rects.push((x0, py, x1, py + 1));
        }
    }

    rects
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct ShadowRect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    rad: f32,
    flat_top: bool,
    border_rgb: Option<u32>,
    corner_alpha: u8,
    shadow: bool,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct ShadowStyle {
    dy_key: f32,
    inv_sigma_key: f32,
    dy_amb: f32,
    inv_sigma_amb: f32,
    key_peak: f32,
    amb_peak: f32,
    edge_peak: f32,
    flat_ramp: f32,
    inner_end: f32,
}

#[cfg(any(windows, test))]
impl ShadowStyle {
    fn new(scale: f32, is_dark: bool) -> Self {
        let s = scale.max(1.0);
        let (key_peak, amb_peak, edge_peak) = if is_dark {
            (0.14_f32, 0.08_f32, 0.045_f32)
        } else {
            (0.058_f32, 0.034_f32, 0.022_f32)
        };
        Self {
            dy_key: 3.0 * s,
            inv_sigma_key: 1.0 / (7.5 * s),
            dy_amb: 1.0 * s,
            inv_sigma_amb: 1.0 / (2.8 * s),
            key_peak,
            amb_peak,
            edge_peak,
            flat_ramp: 4.0 * s,
            inner_end: -(s + 0.25).min(1.5),
        }
    }
}

#[cfg(any(windows, test))]
#[inline(always)]
fn composite_popup_overlay_pixel(
    fx: f32,
    fy: f32,
    pre: &[ShadowRect],
    style: ShadowStyle,
) -> u32 {
    let mut shadow_alpha = 0.0_f32;
    let mut best_border_alpha = 0.0_f32;
    let mut best_border_rgb = 0u32;
    let mut inside_unbordered = false;

    for r in pre {
        if fx < r.min_x || fx > r.max_x || fy < r.min_y || fy > r.max_y {
            continue;
        }
        let sdf = |y: f32| {
            rounded_rect_sdf_parts(fx, y, r.left, r.top, r.right, r.bottom, r.rad, r.flat_top)
        };
        let (d, qx, qy, top_half) = sdf(fy);
        let corner_w = if r.rad > 0.0 && !(r.flat_top && top_half) {
            let wx = ((qx + 1.5) / 1.5).clamp(0.0, 1.0);
            let wy = ((qy + 1.5) / 1.5).clamp(0.0, 1.0);
            wx * wy
        } else {
            0.0
        };

        // Strictly inside any popup body or non-rounded straight interior: let chrome HWND paint untouched.
        // A see-through or edge-only rim never overlaps the body either: it would tint it twice.
        if d <= style.inner_end
            || (d <= -0.5 && (corner_w <= 0.0 || !r.shadow || r.corner_alpha < 255))
        {
            return 0;
        }

        let corner_scale = f32::from(r.corner_alpha) / 255.0;
        let has_corner_border = corner_scale > 0.002 && r.border_rgb.is_some() && corner_w > 0.0;
        if has_corner_border && d < 0.5 {
            let edge_cov = if d <= -0.5 {
                ((d - style.inner_end) / (-0.5 - style.inner_end)).clamp(0.0, 1.0)
            } else {
                (0.5 - d).clamp(0.0, 1.0)
            };
            let b_alpha = edge_cov * corner_w * corner_scale;
            if b_alpha > best_border_alpha {
                best_border_alpha = b_alpha;
                best_border_rgb = r.border_rgb.unwrap_or(0);
            }
        }

        if d <= 0.0 && !has_corner_border {
            inside_unbordered = true;
            continue;
        }

        // Only add shadow outside the clip seam (`d > -0.5`) when either outside `d > 0`
        // or underneath the semi-transparent outer feather of a smooth corner border.
        if r.shadow && (d > 0.0 || (has_corner_border && d > -0.5)) {
            let d_key = sdf(fy - style.dy_key).0.max(0.0);
            let d_amb = sdf(fy - style.dy_amb).0.max(0.0);

            let tk = d_key * style.inv_sigma_key;
            let ta = d_amb * style.inv_sigma_amb;
            let mut a = (-tk * tk).exp() * style.key_peak + (-ta * ta).exp() * style.amb_peak;
            let d_pos = d.max(0.0);
            if d_pos < 1.35 {
                a += (1.0 - d_pos / 1.35) * style.edge_peak;
            }
            if r.flat_top && fy < r.top + style.flat_ramp {
                a *= ((fy - r.top) / style.flat_ramp).clamp(0.0, 1.0);
            }
            if d <= 0.0 {
                let shadow_ramp = ((d + 0.5) / 0.5).clamp(0.0, 1.0);
                a *= corner_scale * shadow_ramp;
            }
            let a = a.min(1.0);
            shadow_alpha = 1.0 - (1.0 - shadow_alpha) * (1.0 - a);
        }
    }

    if inside_unbordered && best_border_alpha <= 0.002 {
        return 0;
    }

    let a_b = best_border_alpha;
    let a_s = shadow_alpha;
    let a_out = (a_b + a_s * (1.0 - a_b)).clamp(0.0, 1.0);
    if a_out <= 0.002 {
        return 0;
    }
    let a_u8 = (a_out * 255.0).round().clamp(0.0, 255.0) as u32;
    if a_b <= 0.002 {
        return a_u8 << 24;
    }
    let br = ((best_border_rgb >> 16) & 0xFF) as f32;
    let bg = ((best_border_rgb >> 8) & 0xFF) as f32;
    let bb = (best_border_rgb & 0xFF) as f32;
    let max_c = a_u8 as f32;
    let r_u8 = (br * a_b).round().clamp(0.0, max_c) as u32;
    let g_u8 = (bg * a_b).round().clamp(0.0, max_c) as u32;
    let b_u8 = (bb * a_b).round().clamp(0.0, max_c) as u32;
    (a_u8 << 24) | (r_u8 << 16) | (g_u8 << 8) | b_u8
}

#[cfg(windows)]
fn hide_shadow_entry(entry: &mut PopupShadowState) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{ShowWindow, SW_HIDE},
    };
    if entry.visible && entry.hwnd != 0 {
        unsafe {
            let _ = ShowWindow(HWND(entry.hwnd), SW_HIDE);
        }
        entry.visible = false;
    }
}

#[cfg(windows)]
fn sync_popup_shadow(
    owner_hwnd: isize,
    rects: &[PhysicalClipRect],
    scale_factor: f64,
    is_dark: bool,
    window_w: i32,
    window_h: i32,
) {
    use windows::Win32::{
        Foundation::{COLORREF, HANDLE, HINSTANCE, HWND, POINT, SIZE},
        Graphics::Gdi::{
            ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
            SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            BLENDFUNCTION, DIB_RGB_COLORS, HDC,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SetWindowPos, ShowWindow, UpdateLayeredWindow, HMENU,
            SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, ULW_ALPHA, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
        },
    };

    if owner_hwnd == 0 || rects.is_empty() || window_w <= 0 || window_h <= 0 {
        hide_popup_shadow();
        return;
    }

    let mut clamped: Vec<PhysicalClipRect> = rects
        .iter()
        .filter_map(|r| {
            let left = r.x.clamp(0, window_w);
            let top = r.y.clamp(0, window_h);
            let right = (r.x + r.width).clamp(left, window_w);
            let bottom = (r.y + r.height).clamp(top, window_h);
            if right > left && bottom > top {
                Some(PhysicalClipRect {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                    radius: r.radius.min((right - left) / 2).min((bottom - top) / 2),
                    ..*r
                })
            } else {
                None
            }
        })
        .collect();

    if clamped.is_empty() {
        hide_popup_shadow();
        return;
    }

    clamped.sort_unstable_by_key(|r| {
        (
            r.x,
            r.y,
            r.width,
            r.height,
            r.radius,
            r.flat_top,
            r.border_rgb,
            r.corner_alpha,
            r.shadow,
        )
    });

    let s = scale_factor.max(1.0) as f32;
    let pad_side = (18.0 * s).round() as i32;
    let pad_top = (14.0 * s).round() as i32;
    let pad_bottom = (22.0 * s).round() as i32;

    let mut bx0 = i32::MAX;
    let mut by0 = i32::MAX;
    let mut bx1 = i32::MIN;
    let mut by1 = i32::MIN;
    for r in &clamped {
        bx0 = bx0.min(r.x - pad_side);
        by0 = by0.min(if r.flat_top { r.y } else { r.y - pad_top });
        bx1 = bx1.max(r.x + r.width + pad_side);
        by1 = by1.max(r.y + r.height + pad_bottom);
    }

    // Clamp shadow bitmap strictly to the main window client area so shadows
    // never bleed onto the desktop or adjacent monitors when maximized/snapped.
    let bx0 = bx0.clamp(0, window_w);
    let by0 = by0.clamp(0, window_h);
    let bx1 = bx1.clamp(bx0, window_w);
    let by1 = by1.clamp(by0, window_h);
    if bx1 <= bx0 || by1 <= by0 {
        hide_popup_shadow();
        return;
    }

    let bmp_w = bx1 - bx0;
    let bmp_h = by1 - by0;
    if bmp_w > 8192 || bmp_h > 8192 {
        tracing::warn!(
            target: "ventus::layout",
            bmp_w,
            bmp_h,
            "skipping popup shadow exceeding max bitmap size"
        );
        hide_popup_shadow();
        return;
    }

    let mut screen_pt = POINT { x: bx0, y: by0 };
    unsafe {
        if !ClientToScreen(HWND(owner_hwnd), &mut screen_pt).as_bool() {
            hide_popup_shadow();
            return;
        }
    }

    let rel_rects: Vec<PhysicalClipRect> = clamped
        .iter()
        .map(|r| PhysicalClipRect {
            x: r.x - bx0,
            y: r.y - by0,
            ..*r
        })
        .collect();

    let bitmap_key = PopupShadowBitmapKey {
        rel_rects,
        is_dark,
        scale_bits: scale_factor.to_bits(),
        bmp_w,
        bmp_h,
    };

    POPUP_SHADOW.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(existing) = slot.as_ref() {
            if existing.owner_hwnd != owner_hwnd {
                if existing.hwnd != 0 {
                    unsafe {
                        let _ = DestroyWindow(HWND(existing.hwnd));
                    }
                }
                *slot = None;
            }
        }

        if slot.is_none() {
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    windows::core::w!("STATIC"),
                    windows::core::w!(""),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    HWND(owner_hwnd),
                    HMENU(0),
                    HINSTANCE(0),
                    None,
                )
            };
            if hwnd.0 == 0 {
                return;
            }
            *slot = Some(PopupShadowState {
                owner_hwnd,
                hwnd: hwnd.0 as isize,
                visible: false,
                client_x: bx0,
                client_y: by0,
                screen_x: screen_pt.x,
                screen_y: screen_pt.y,
                last_bitmap: None,
            });
        }

        let Some(entry) = slot.as_mut() else {
            return;
        };

        // Fast path: identical relative shadow geometry — reposition/show without redrawing CPU bitmap.
        if entry.last_bitmap.as_ref() == Some(&bitmap_key) {
            if !entry.visible || entry.screen_x != screen_pt.x || entry.screen_y != screen_pt.y {
                unsafe {
                    let _ = SetWindowPos(
                        HWND(entry.hwnd),
                        HWND(0),
                        screen_pt.x,
                        screen_pt.y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    if !entry.visible {
                        let _ = ShowWindow(HWND(entry.hwnd), SW_SHOWNOACTIVATE);
                        entry.visible = true;
                    }
                }
                entry.client_x = bx0;
                entry.client_y = by0;
                entry.screen_x = screen_pt.x;
                entry.screen_y = screen_pt.y;
            }
            return;
        }

        unsafe {
            let mem_dc = CreateCompatibleDC(HDC(0));
            if mem_dc.0 == 0 {
                hide_shadow_entry(entry);
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp_w,
                    biHeight: -bmp_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, HANDLE(0), 0)
            else {
                let _ = DeleteDC(mem_dc);
                hide_shadow_entry(entry);
                return;
            };
            if bits.is_null() {
                let _ = DeleteObject(dib);
                let _ = DeleteDC(mem_dc);
                hide_shadow_entry(entry);
                return;
            }

            let pixels =
                std::slice::from_raw_parts_mut(bits as *mut u32, (bmp_w * bmp_h) as usize);

            let style = ShadowStyle::new(s, is_dark);
            let pad_side_f = pad_side as f32;
            let pad_top_f = pad_top as f32;
            let pad_bottom_f = pad_bottom as f32;

            let pre: Vec<ShadowRect> = clamped
                .iter()
                .map(|r| {
                    let left = r.x as f32;
                    let top = r.y as f32;
                    let right = (r.x + r.width) as f32;
                    let bottom = (r.y + r.height) as f32;
                    ShadowRect {
                        left,
                        top,
                        right,
                        bottom,
                        rad: r.radius as f32,
                        flat_top: r.flat_top,
                        border_rgb: r.border_rgb,
                        corner_alpha: r.corner_alpha,
                        shadow: r.shadow,
                        min_x: left - pad_side_f,
                        max_x: right + pad_side_f,
                        min_y: if r.flat_top { top } else { top - pad_top_f },
                        max_y: bottom + pad_bottom_f,
                    }
                })
                .collect();

            // CreateDIBSection zero-initializes pixel memory, so we can skip interior spans
            // completely (for a typical popup, ~85% of pixels are strictly inside the opaque rect).
            let single_rect = (pre.len() == 1).then(|| &pre[0]);
            for py in 0..bmp_h {
                let fy = (by0 + py) as f32 + 0.5;
                let row_offset = (py * bmp_w) as usize;
                let skip_span = single_rect.and_then(|r| {
                    let margin = 2.0_f32;
                    let top_inner = if r.flat_top {
                        r.top
                    } else {
                        r.top + r.rad + margin
                    };
                    let inset = if fy >= top_inner && fy <= r.bottom - r.rad - margin {
                        0.0
                    } else if fy > r.top + margin && fy < r.bottom - margin {
                        r.rad + margin
                    } else {
                        return None;
                    };
                    let skip_start = ((r.left + inset - bx0 as f32).ceil() as i32).clamp(0, bmp_w);
                    let skip_end =
                        ((r.right - inset - bx0 as f32).floor() as i32).clamp(skip_start, bmp_w);
                    (skip_end > skip_start).then_some((skip_start, skip_end))
                });
                let mut px = 0i32;
                while px < bmp_w {
                    if let Some((skip_start, skip_end)) = skip_span {
                        if px == skip_start {
                            px = skip_end;
                            continue;
                        }
                    }
                    let fx = (bx0 + px) as f32 + 0.5;
                    let pixel = composite_popup_overlay_pixel(fx, fy, &pre, style);
                    if pixel != 0 {
                        pixels[row_offset + px as usize] = pixel;
                    }
                    px += 1;
                }
            }

            let old_obj = SelectObject(mem_dc, dib);
            let dst_pt = POINT {
                x: screen_pt.x,
                y: screen_pt.y,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let sz = SIZE {
                cx: bmp_w,
                cy: bmp_h,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let updated = UpdateLayeredWindow(
                HWND(entry.hwnd),
                HDC(0),
                Some(&dst_pt),
                Some(&sz),
                mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);

            if updated.is_err() {
                hide_shadow_entry(entry);
                return;
            }

            if !entry.visible {
                let _ = ShowWindow(HWND(entry.hwnd), SW_SHOWNOACTIVATE);
                entry.visible = true;
            }
            entry.client_x = bx0;
            entry.client_y = by0;
            entry.screen_x = screen_pt.x;
            entry.screen_y = screen_pt.y;
            entry.last_bitmap = Some(bitmap_key);
        }
    });
}

#[cfg(windows)]
fn sync_popup_shadow_position(owner_hwnd: isize) {
    use windows::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER},
    };
    if owner_hwnd == 0 {
        return;
    }
    POPUP_SHADOW.with(|cell| {
        let mut slot = cell.borrow_mut();
        let Some(entry) = slot.as_mut() else {
            return;
        };
        if entry.owner_hwnd != owner_hwnd || !entry.visible || entry.hwnd == 0 {
            return;
        }
        let mut pt = POINT {
            x: entry.client_x,
            y: entry.client_y,
        };
        unsafe {
            if ClientToScreen(HWND(owner_hwnd), &mut pt).as_bool() {
                let _ = SetWindowPos(
                    HWND(entry.hwnd),
                    HWND(0),
                    pt.x,
                    pt.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                entry.screen_x = pt.x;
                entry.screen_y = pt.y;
            } else {
                hide_shadow_entry(entry);
            }
        }
    });
}

#[cfg(windows)]
fn hide_popup_shadow() {
    POPUP_SHADOW.with(|cell| {
        if let Some(entry) = cell.borrow_mut().as_mut() {
            hide_shadow_entry(entry);
        }
    });
}

#[cfg(windows)]
fn destroy_popup_shadow() {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::DestroyWindow};
    POPUP_SHADOW.with(|cell| {
        if let Some(entry) = cell.borrow_mut().take() {
            if entry.hwnd != 0 {
                unsafe {
                    let _ = DestroyWindow(HWND(entry.hwnd));
                }
            }
        }
    });
}

#[cfg(windows)]
fn set_chrome_clip_region(
    hwnd: isize,
    window_w: u32,
    window_h: u32,
    sidebar_w: u32,
    toolbar_h: u32,
    ai_sidebar_w: u32,
    ai_open: bool,
    overlay_open: bool,
    floating_rects: &[PhysicalClipRect],
    app_w: u32,
    app_open: bool,
    app_header_h: u32,
    app_body_chrome_owned: bool,
) {
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            CombineRgn, CreateRectRgn, DeleteObject, ExtCreateRegion, HRGN, RDH_RECTANGLES,
            RGNDATA, RGNDATAHEADER, RGN_OR,
        },
    };

    unsafe fn create_rounded_rect_rgn(
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        radius: i32,
        flat_top: bool,
    ) -> HRGN {
        let r = radius.min((right - left) / 2).min((bottom - top) / 2);
        if r <= 0 {
            return CreateRectRgn(left, top, right, bottom);
        }
        let spans = rounded_rect_scanlines(left, top, right, bottom, r, flat_top);
        if spans.is_empty() {
            return CreateRectRgn(left, top, right, bottom);
        }
        let mut bound_left = i32::MAX;
        let mut bound_top = i32::MAX;
        let mut bound_right = i32::MIN;
        let mut bound_bottom = i32::MIN;
        for &(x0, y0, x1, y1) in &spans {
            bound_left = bound_left.min(x0);
            bound_top = bound_top.min(y0);
            bound_right = bound_right.max(x1);
            bound_bottom = bound_bottom.max(y1);
        }
        let header_size = std::mem::size_of::<RGNDATAHEADER>();
        let rect_size = std::mem::size_of::<RECT>();
        let total_bytes = header_size + spans.len() * rect_size;
        let word_count = total_bytes.div_ceil(std::mem::size_of::<u32>());
        let mut buf = vec![0u32; word_count];
        let hdr = RGNDATAHEADER {
            dwSize: header_size as u32,
            iType: RDH_RECTANGLES,
            nCount: spans.len() as u32,
            nRgnSize: (spans.len() * rect_size) as u32,
            rcBound: RECT {
                left: bound_left,
                top: bound_top,
                right: bound_right,
                bottom: bound_bottom,
            },
        };
        let base = buf.as_mut_ptr() as *mut u8;
        std::ptr::write(base as *mut RGNDATAHEADER, hdr);
        let rects_ptr = base.add(header_size) as *mut RECT;
        for (i, &(x0, y0, x1, y1)) in spans.iter().enumerate() {
            std::ptr::write(
                rects_ptr.add(i),
                RECT {
                    left: x0,
                    top: y0,
                    right: x1,
                    bottom: y1,
                },
            );
        }
        let rgn = ExtCreateRegion(None, total_bytes as u32, base as *const RGNDATA);
        if rgn.is_invalid() {
            tracing::warn!(
                target: "ventus::layout",
                left,
                top,
                right,
                bottom,
                radius = r,
                "ExtCreateRegion failed for rounded popup clip; falling back to rect region"
            );
            return CreateRectRgn(left, top, right, bottom);
        }
        rgn
    }

    #[derive(Clone, Copy)]
    struct ClipSpec<'a> {
        window_w: u32,
        window_h: u32,
        sidebar_w: u32,
        toolbar_h: u32,
        ai_sidebar_w: u32,
        ai_open: bool,
        overlay_open: bool,
        floating_rects: &'a [PhysicalClipRect],
        app_w: u32,
        app_open: bool,
        app_header_h: u32,
        app_body_chrome_owned: bool,
    }

    // Merge each temporary handle and release it even if the union fails.
    unsafe fn union_region(dst: HRGN, src: HRGN) -> bool {
        if src.is_invalid() {
            return false;
        }
        let combined = CombineRgn(dst, dst, src, RGN_OR).0 != 0;
        let _ = DeleteObject(src);
        combined
    }

    unsafe fn create_region(spec: ClipSpec<'_>) -> Option<HRGN> {
        if spec.overlay_open {
            let region = CreateRectRgn(0, 0, spec.window_w as i32, spec.window_h as i32);
            return (!region.is_invalid()).then_some(region);
        }

        let toolbar = CreateRectRgn(0, 0, spec.window_w as i32, spec.toolbar_h as i32);
        if toolbar.is_invalid() {
            return None;
        }
        if fill_region(toolbar, spec) {
            Some(toolbar)
        } else {
            let _ = DeleteObject(toolbar);
            None
        }
    }

    unsafe fn fill_region(toolbar: HRGN, spec: ClipSpec<'_>) -> bool {
        let sidebar = CreateRectRgn(
            0,
            spec.toolbar_h as i32,
            spec.sidebar_w as i32,
            spec.window_h as i32,
        );
        if !union_region(toolbar, sidebar) {
            return false;
        }

        if spec.ai_open {
            let left = spec.window_w.saturating_sub(spec.ai_sidebar_w) as i32;
            let ai = CreateRectRgn(
                left,
                spec.toolbar_h as i32,
                spec.window_w as i32,
                spec.window_h as i32,
            );
            if !union_region(toolbar, ai) {
                return false;
            }
        }

        if spec.app_open {
            let left = spec.window_w.saturating_sub(spec.app_w) as i32;
            let header_bottom = (spec.toolbar_h + spec.app_header_h).min(spec.window_h) as i32;
            let header = CreateRectRgn(
                left,
                spec.toolbar_h as i32,
                spec.window_w as i32,
                header_bottom,
            );
            if !union_region(toolbar, header) {
                return false;
            }
            if spec.app_body_chrome_owned {
                let body = CreateRectRgn(
                    left,
                    header_bottom,
                    spec.window_w as i32,
                    spec.window_h as i32,
                );
                if !union_region(toolbar, body) {
                    return false;
                }
            }
        }

        for rect in spec.floating_rects {
            let left = rect.x.clamp(0, spec.window_w as i32);
            let top = rect.y.clamp(0, spec.window_h as i32);
            let right = (rect.x + rect.width).clamp(left, spec.window_w as i32);
            let bottom = (rect.y + rect.height).clamp(top, spec.window_h as i32);
            if right > left && bottom > top {
                let floating =
                    create_rounded_rect_rgn(left, top, right, bottom, rect.radius, rect.flat_top);
                if !union_region(toolbar, floating) {
                    return false;
                }
            }
        }

        true
    }

    let mut sorted_rects: Vec<(i32, i32, i32, i32, i32, bool)> = floating_rects
        .iter()
        .map(|r| (r.x, r.y, r.width, r.height, r.radius, r.flat_top))
        .collect();
    sorted_rects.sort_unstable();
    let cache_key = ChromeClipCacheKey {
        hwnd,
        window_w,
        window_h,
        sidebar_w,
        toolbar_h,
        ai_sidebar_w,
        ai_open,
        overlay_open,
        app_w,
        app_open,
        app_header_h,
        app_body_chrome_owned,
        floating_rects: sorted_rects,
    };
    let unchanged = LAST_CHROME_CLIP.with(|c| c.borrow().as_ref() == Some(&cache_key));
    if unchanged {
        return;
    }

    unsafe {
        let spec = ClipSpec {
            window_w,
            window_h,
            sidebar_w,
            toolbar_h,
            ai_sidebar_w,
            ai_open,
            overlay_open,
            floating_rects,
            app_w,
            app_open,
            app_header_h,
            app_body_chrome_owned,
        };
        let Some(region) = create_region(spec) else {
            return;
        };
        if !install_window_region(hwnd, region) {
            return;
        }
    }
    LAST_CHROME_CLIP.with(|c| {
        *c.borrow_mut() = Some(cache_key);
    });
}

#[cfg(windows)]
fn set_content_clip_region(hwnd: isize, width: u32, height: u32, cut_w: u32) {
    let key = if cut_w == 0 {
        (0, 0, 0)
    } else {
        (width, height, cut_w)
    };
    let unchanged = LAST_CONTENT_CLIP.with(|c| c.borrow().get(&hwnd).copied() == Some(key));
    if unchanged {
        return;
    }
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, HRGN};

    unsafe {
        let region = if cut_w == 0 {
            HRGN(0)
        } else {
            let (left, right, bottom) = if cut_w >= width {
                (0, 0, 0)
            } else {
                (
                    cut_w.min(width).max(1) as i32,
                    width.max(1) as i32,
                    height.max(1) as i32,
                )
            };
            let region = CreateRectRgn(left, 0, right, bottom);
            if region.is_invalid() {
                return;
            }
            region
        };
        if install_window_region(hwnd, region) {
            LAST_CONTENT_CLIP.with(|c| {
                c.borrow_mut().insert(hwnd, key);
            });
        }
    }
}

#[cfg(windows)]
unsafe fn install_window_region(
    hwnd: isize,
    region: windows::Win32::Graphics::Gdi::HRGN,
) -> bool {
    use windows::Win32::{
        Foundation::HWND,
        Graphics::Gdi::{DeleteObject, SetWindowRgn},
    };

    if SetWindowRgn(HWND(hwnd), region, false) != 0 {
        return true;
    }
    // User32 takes ownership only on success. A null handle requests clearing the region.
    if !region.is_invalid() {
        let _ = DeleteObject(region);
    }
    false
}

#[cfg(all(test, windows))]
mod clip_cache_tests {
    use super::*;

    #[test]
    fn failed_window_region_updates_remain_retryable() {
        set_chrome_clip_region(0, 800, 600, 200, 40, 0, false, false, &[], 0, false, 0, false);
        set_content_clip_region(0, 800, 600, 200);
        set_content_clip_region(0, 800, 600, 800);
        set_content_clip_region(0, 800, 600, 0);

        assert!(LAST_CHROME_CLIP.with(|cache| cache.borrow().is_none()));
        assert!(LAST_CONTENT_CLIP.with(|cache| !cache.borrow().contains_key(&0)));
    }

    #[test]
    fn content_cut_w_clips_full_width_only_when_glass_and_cover_active() {
        let root = std::env::temp_dir().join(format!("ventus-cut-{}", uuid::Uuid::new_v4()));
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &root,
            "test".into(),
            "test".into(),
        );
        let config = LayoutConfig {
            sidebar_expanded_w: 240,
            sidebar_collapsed_w: 52,
            ai_sidebar_w: 340,
            min_content_w: 320,
            min_ai_sidebar_w: 280,
            app_sidebar_w: 380,
            app_header_h: 46,
        };
        let mut layout = AppLayout::calculate(PhysicalSize::new(1200, 800), 1.0, &state, &config);
        state.settings.appearance.transparent_glass = true;
        state.content_cover_open = true;

        GLASS_ACTIVE.with(|g| g.set(false));
        assert_eq!(content_cut_w(&state, layout), 0);

        GLASS_ACTIVE.with(|g| g.set(true));
        assert_eq!(content_cut_w(&state, layout), layout.content.width.max(1));

        state.content_cover_open = false;
        assert_eq!(content_cut_w(&state, layout), 0);

        state.content_cover_open = true;
        layout.content.width = 0;
        assert_eq!(content_cut_w(&state, layout), 1);

        GLASS_ACTIVE.with(|g| g.set(false));
    }

    #[test]
    fn floating_sidebar_shows_only_a_page_that_blurs_itself() {
        let root = std::env::temp_dir().join(format!("ventus-frost-{}", uuid::Uuid::new_v4()));
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &root,
            "test".into(),
            "test".into(),
        );
        state.settings.appearance.sidebar_mode = config::SidebarMode::AutoHide;
        let config = LayoutConfig {
            sidebar_expanded_w: 240,
            sidebar_collapsed_w: 52,
            ai_sidebar_w: 340,
            min_content_w: 320,
            min_ai_sidebar_w: 280,
            app_sidebar_w: 380,
            app_header_h: 46,
        };
        let layout_of =
            |state: &AppState| AppLayout::calculate(PhysicalSize::new(1200, 800), 1.0, state, &config);
        GLASS_ACTIVE.with(|g| g.set(true));
        state.tab_manager.active_tab_id = Some("a".into());
        assert!(!chrome_needs_top(&state));
        assert_eq!(layout_of(&state).clip_sidebar_w, 0);

        // The slide: the sidebar is on top over its full width at once, and the page stays whole.
        state.sidebar_auto_hide_open = true;
        let layout = layout_of(&state);
        assert!(chrome_needs_top(&state));
        assert_eq!(layout.clip_sidebar_w, 240);
        assert_eq!(sidebar_cut_w(&state, layout), 0);

        // Asked to blur itself, the page is cut away until it does.
        state.sidebar_frost = Some(("a".into(), false));
        assert_eq!(sidebar_cut_w(&state, layout), 240);
        state.sidebar_frost = Some(("a".into(), true));
        assert_eq!(sidebar_cut_w(&state, layout), 0);
        // Another tab opened from the sidebar has no blur yet.
        state.tab_manager.active_tab_id = Some("b".into());
        assert_eq!(sidebar_cut_w(&state, layout), 240);
        GLASS_ACTIVE.with(|g| g.set(false));
        assert_eq!(sidebar_cut_w(&state, layout), 0);

        state.sidebar_pinned = true;
        assert!(!chrome_needs_top(&state));
    }
}

#[cfg(windows)]
fn track_content_hwnd(
    hwnd: Option<isize>,
    tab_id: &str,
    content_hwnds: &mut HashMap<String, isize>,
) {
    let Some(hwnd) = hwnd else {
        return;
    };
    content_hwnds.insert(tab_id.to_string(), hwnd);
}

#[cfg(windows)]
fn repaint_content_webview(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
    unsafe {
        // bErase=false: do NOT erase the GDI background. WebView2 renders via DirectComposition,
        // not GDI. Erasing to black (bErase=true) leaves a black hole visible for the brief
        // window between the GDI erase and the DComp surface being composited on top.
        let _ = InvalidateRect(HWND(hwnd), None, false);
        let _ = UpdateWindow(HWND(hwnd));
    }
}

#[cfg(windows)]
fn nudge_active_content(
    content_views: &HashMap<String, WebView>,
    content_hwnds: &HashMap<String, isize>,
    state: &AppState,
    layout: AppLayout,
) {
    if chrome_needs_top(state) {
        return;
    }
    let Some(id) = state.tab_manager.active_tab_id.as_deref() else {
        return;
    };
    let Some(wv) = content_views.get(id) else {
        return;
    };
    wake_content_webview(wv);
    let _ = wv.set_visible(false);
    let _ = wv.set_visible(true);
    #[cfg(windows)]
    if let Some(hwnd) = webview_hwnd(wv) {
        LAST_CONTENT_VISIBLE.with(|c| {
            c.borrow_mut().insert(hwnd, true);
        });
    }
    let _ = wv.focus();
    #[cfg(windows)]
    let _ = set_content_bounds_win(wv, layout.content, true);
    #[cfg(not(windows))]
    set_content_bounds(wv, layout.content);
    if let Some(&hwnd) = content_hwnds.get(id) {
        repaint_content_webview(hwnd);
    }
}

#[cfg(windows)]
fn heal_active_content(
    content_views: &HashMap<String, WebView>,
    content_hwnds: &HashMap<String, isize>,
    state: &AppState,
    layout: AppLayout,
) {
    if chrome_needs_top(state) {
        return;
    }
    let Some(id) = state.tab_manager.active_tab_id.as_deref() else {
        return;
    };
    let Some(wv) = content_views.get(id) else {
        return;
    };
    set_content_bounds(wv, layout.content);
    wake_content_webview(wv);
    let hwnd = content_hwnds.get(id).copied().or_else(|| webview_hwnd(wv));
    let Some(hwnd) = hwnd else {
        return;
    };
    bring_hwnd_to_top(hwnd);
    repaint_content_webview(hwnd);
}

#[cfg(all(test, windows))]
mod resize_border_tests {
    use super::nc_resize_hit_test;
    use windows::Win32::UI::WindowsAndMessaging::{
        HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOPLEFT, HTTOPRIGHT,
    };

    const WINDOW: (i32, i32, i32, i32) = (100, 50, 900, 650);
    const CLIENT: (i32, i32, i32, i32) = (108, 50, 892, 642);

    #[test]
    fn ignores_points_inside_client_area_and_scrollbar() {
        assert_eq!(nc_resize_hit_test(108, 50, CLIENT, WINDOW), None);
        assert_eq!(nc_resize_hit_test(500, 300, CLIENT, WINDOW), None);
        // Inside right-side scrollbar track up to client_right - 1
        assert_eq!(nc_resize_hit_test(875, 300, CLIENT, WINDOW), None);
        assert_eq!(nc_resize_hit_test(891, 300, CLIENT, WINDOW), None);
        assert_eq!(nc_resize_hit_test(891, 641, CLIENT, WINDOW), None);
    }

    #[test]
    fn hits_outer_non_client_edges() {
        assert_eq!(nc_resize_hit_test(892, 300, CLIENT, WINDOW), Some(HTRIGHT));
        assert_eq!(nc_resize_hit_test(899, 300, CLIENT, WINDOW), Some(HTRIGHT));
        assert_eq!(nc_resize_hit_test(400, 642, CLIENT, WINDOW), Some(HTBOTTOM));
        assert_eq!(nc_resize_hit_test(400, 649, CLIENT, WINDOW), Some(HTBOTTOM));
        assert_eq!(nc_resize_hit_test(100, 300, CLIENT, WINDOW), Some(HTLEFT));
        assert_eq!(nc_resize_hit_test(107, 300, CLIENT, WINDOW), Some(HTLEFT));
    }

    #[test]
    fn hits_outer_corners() {
        assert_eq!(
            nc_resize_hit_test(895, 645, CLIENT, WINDOW),
            Some(HTBOTTOMRIGHT)
        );
        assert_eq!(
            nc_resize_hit_test(890, 645, CLIENT, WINDOW),
            Some(HTBOTTOMRIGHT)
        );
        assert_eq!(
            nc_resize_hit_test(102, 645, CLIENT, WINDOW),
            Some(HTBOTTOMLEFT)
        );
        assert_eq!(
            nc_resize_hit_test(110, 645, CLIENT, WINDOW),
            Some(HTBOTTOMLEFT)
        );
        assert_eq!(
            nc_resize_hit_test(895, 55, CLIENT, WINDOW),
            Some(HTTOPRIGHT)
        );
        assert_eq!(
            nc_resize_hit_test(102, 55, CLIENT, WINDOW),
            Some(HTTOPLEFT)
        );
    }

    #[test]
    fn ignores_points_outside_window() {
        assert_eq!(nc_resize_hit_test(99, 300, CLIENT, WINDOW), None);
        assert_eq!(nc_resize_hit_test(900, 300, CLIENT, WINDOW), None);
        assert_eq!(nc_resize_hit_test(500, 49, CLIENT, WINDOW), None);
        assert_eq!(nc_resize_hit_test(500, 650, CLIENT, WINDOW), None);
    }
}

#[cfg(test)]
mod clip_rect_tests {
    use super::app::ChromeClipRect;

    #[test]
    fn to_physical_snaps_strictly_inward_at_fractional_dpi() {
        for scale in [1.0, 1.25, 1.5, 1.75] {
            let rect = ChromeClipRect {
                x: 100.4,
                y: 48.3,
                width: 360.0,
                height: 430.2,
                radius: 14.0,
                flat_top: false,
                border_rgb: Some(0xDCDCE2),
                corner_alpha: 255,
            };
            let phys = rect.to_physical(scale);
            assert!(phys.width >= 1 && phys.height >= 1);
            assert!(
                (phys.x as f64) >= rect.x * scale,
                "left {} leaked outside {} at scale {}",
                phys.x,
                rect.x * scale,
                scale
            );
            assert!(
                (phys.y as f64) >= rect.y * scale,
                "top {} leaked outside {} at scale {}",
                phys.y,
                rect.y * scale,
                scale
            );
            assert!(
                ((phys.x + phys.width) as f64) <= (rect.x + rect.width) * scale,
                "right {} leaked outside {} at scale {}",
                phys.x + phys.width,
                (rect.x + rect.width) * scale,
                scale
            );
            assert!(
                ((phys.y + phys.height) as f64) <= (rect.y + rect.height) * scale,
                "bottom {} leaked outside {} at scale {}",
                phys.y + phys.height,
                (rect.y + rect.height) * scale,
                scale
            );
            assert!(
                (phys.radius as f64) <= rect.radius * scale,
                "radius {} exceeded {} at scale {}",
                phys.radius,
                rect.radius * scale,
                scale
            );
        }
    }

    #[test]
    fn to_physical_keeps_full_size_for_edges_already_on_the_pixel_grid() {
        for scale in [1.0, 1.1, 1.25, 1.5, 1.75, 2.0] {
            for px in 0..2000 {
                let rect = ChromeClipRect {
                    x: f64::from(px) / scale,
                    y: f64::from(px) / scale,
                    width: 28.0,
                    height: 28.0,
                    radius: 14.0,
                    flat_top: false,
                    border_rgb: None,
                    corner_alpha: 255,
                };
                let phys = rect.to_physical(scale);
                assert_eq!((phys.x, phys.y), (px, px), "scale {scale}");
                assert_eq!(phys.width, (28.0 * scale + 1e-3).floor() as i32, "scale {scale}");
            }
        }
    }

    #[test]
    fn to_physical_enforces_minimum_one_pixel_extent() {
        let tiny = ChromeClipRect {
            x: 10.6,
            y: 20.6,
            width: 0.2,
            height: 0.2,
            radius: 0.0,
            flat_top: true,
            border_rgb: None,
            corner_alpha: 255,
        };
        let phys = tiny.to_physical(1.25);
        assert_eq!(phys.width, 1);
        assert_eq!(phys.height, 1);
        assert!(phys.flat_top);
    }

    #[test]
    fn rounded_rect_scanlines_match_sdf_clip_threshold_for_every_pixel() {
        let cases: &[(i32, i32, i32, i32, &[i32])] = &[
            (12, 24, 92, 104, &[0, 1, 8, 10, 14, 16, 21]),
            // Odd dimensions and tight pill/circle radii (w == 2 * r)
            (7, 13, 68, 76, &[0, 1, 14, 30, 50]),
            (10, 10, 38, 38, &[14]),
            // 1x1 degenerate extent
            (5, 5, 6, 6, &[0, 4]),
        ];
        for &(left, top, right, bottom, radii) in cases {
            for flat_top in [false, true] {
                for &radius in radii {
                    let spans =
                        super::rounded_rect_scanlines(left, top, right, bottom, radius, flat_top);
                    let mut prev_y1 = top;
                    for &(x0, y0, x1, y1) in &spans {
                        assert!(x0 >= left && x1 <= right && x1 > x0);
                        assert!(y0 >= prev_y1 && y1 <= bottom && y1 > y0);
                        prev_y1 = y1;
                    }
                    let in_spans = |px: i32, py: i32| {
                        spans
                            .iter()
                            .any(|&(x0, y0, x1, y1)| px >= x0 && px < x1 && py >= y0 && py < y1)
                    };
                    let eff_r = radius.min((right - left) / 2).min((bottom - top) / 2) as f32;
                    for py in (top - 1)..=(bottom) {
                        for px in (left - 1)..=(right) {
                            let d = super::rounded_rect_sdf_parts(
                                px as f32 + 0.5,
                                py as f32 + 0.5,
                                left as f32,
                                top as f32,
                                right as f32,
                                bottom as f32,
                                eff_r,
                                flat_top,
                            )
                            .0;
                            let expected = d <= super::CLIP_SDF_THRESHOLD;
                            assert_eq!(
                                in_spans(px, py),
                                expected,
                                "mismatch at ({px},{py}) rect=({left},{top},{right},{bottom}) radius={radius} flat_top={flat_top} d={d}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn popup_corner_seam_is_continuous_across_clip_boundary_and_respects_animation() {
        let border = 0x00DC_DCE2;
        let base_rect = super::ShadowRect {
            left: 100.0,
            top: 50.0,
            right: 300.0,
            bottom: 250.0,
            rad: 14.0,
            flat_top: false,
            border_rgb: Some(border),
            corner_alpha: 255,
            shadow: true,
            min_x: 82.0,
            max_x: 318.0,
            min_y: 36.0,
            max_y: 272.0,
        };
        let inv_s2 = std::f32::consts::FRAC_1_SQRT_2;

        for (scale, is_dark) in [(1.0_f32, false), (1.5_f32, true), (2.0_f32, false)] {
            let style = super::ShadowStyle::new(scale, is_dark);
            let sample = |rect: super::ShadowRect, dist_from_outer: f32| {
                let r = 14.0 + dist_from_outer;
                let fx = 114.0 - r * inv_s2;
                let fy = 236.0 + r * inv_s2;
                super::composite_popup_overlay_pixel(fx, fy, &[rect], style)
            };

            // Deep inside popup interior -> fully transparent (chrome HWND renders untouched).
            assert_eq!(sample(base_rect, -3.0), 0);

            // Right on the GDI clip seam (d = -0.5) -> fully opaque matching border color.
            let seam = sample(base_rect, -0.5);
            assert_eq!(seam >> 24, 255);
            assert_eq!(seam & 0x00FF_FFFF, border);

            // Just outside GDI clip seam (d = -0.49) -> virtually identical, zero discontinuity.
            let just_out = sample(base_rect, -0.49);
            assert!((just_out >> 24) >= 252);

            // At outer edge (d = 0.0) -> smooth ~50% anti-aliased border blended over shadow.
            let outer = sample(base_rect, 0.0);
            let outer_a = outer >> 24;
            assert!(outer_a > 120 && outer_a < 200, "scale={scale} outer_a={outer_a}");
            assert!(((outer >> 16) & 0xFF) <= outer_a);
            assert!(((outer >> 8) & 0xFF) <= outer_a);
            assert!((outer & 0xFF) <= outer_a);

            // Past outer feather (d = +1.0) -> pure black shadow (RGB == 0, alpha > 0).
            let shadow_only = sample(base_rect, 1.0);
            assert!((shadow_only >> 24) > 0);
            assert_eq!(shadow_only & 0x00FF_FFFF, 0);

            // Straight bottom edge center (far from corners) -> interior pixel stays transparent.
            assert_eq!(
                super::composite_popup_overlay_pixel(200.0, 249.5, &[base_rect], style),
                0
            );

            // While animating (corner_alpha == 0) or unbordered (border_rgb == None) -> no border painted.
            for suppressed in [
                super::ShadowRect { corner_alpha: 0, ..base_rect },
                super::ShadowRect { border_rgb: None, ..base_rect },
            ] {
                assert_eq!(sample(suppressed, -0.5), 0);
                assert_eq!(sample(suppressed, 0.0), 0);
                assert!((sample(suppressed, 1.0) >> 24) > 0);
            }

            // Edge-only overlay (media button) -> same smooth seam, no shadow around it.
            let edge_only = super::ShadowRect { shadow: false, ..base_rect };
            assert_eq!(sample(edge_only, -0.6), 0);
            assert!((sample(edge_only, -0.49) >> 24) >= 252);
            let edge_a = sample(edge_only, 0.0) >> 24;
            assert!((120..=136).contains(&edge_a), "scale={scale} edge_a={edge_a}");
            assert_eq!(sample(edge_only, 1.0), 0);

            // Mid-fade or glass (corner_alpha == 128) -> partial border coverage outside the seam only.
            let mid_rect = super::ShadowRect {
                corner_alpha: 128,
                ..base_rect
            };
            assert_eq!(sample(mid_rect, -0.6), 0);
            let mid_a = sample(mid_rect, -0.49) >> 24;
            assert!(mid_a >= 120 && mid_a <= 136, "scale={scale} mid_a={mid_a}");
        }

        // flat_top: top-left corner stays square (no corner border painted on top edge).
        let flat_rect = super::ShadowRect {
            flat_top: true,
            ..base_rect
        };
        let style = super::ShadowStyle::new(1.0, false);
        assert_eq!(
            super::composite_popup_overlay_pixel(100.5, 50.5, &[flat_rect], style),
            0
        );

        // Overlapping popups: second popup covering first popup's corner suppresses first popup's seam.
        let cover_rect = super::ShadowRect {
            left: 80.0,
            top: 200.0,
            right: 200.0,
            bottom: 300.0,
            rad: 10.0,
            flat_top: false,
            border_rgb: Some(0x002E_2E2E),
            corner_alpha: 255,
            shadow: true,
            min_x: 62.0,
            max_x: 218.0,
            min_y: 186.0,
            max_y: 322.0,
        };
        let fx = 114.0 - 13.5 * inv_s2;
        let fy = 236.0 + 13.5 * inv_s2;
        assert_eq!(
            super::composite_popup_overlay_pixel(fx, fy, &[base_rect, cover_rect], style),
            0
        );
    }
}
