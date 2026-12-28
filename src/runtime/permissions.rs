#[cfg(windows)]
type Wv2PermKind = webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_KIND;

#[cfg(windows)]
type Wv2PermState = webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE;

#[cfg(windows)]
const SITE_PERMISSION_KEYS: [&str; 12] = [
    "microphone",
    "camera",
    "geolocation",
    "notifications",
    "sensors",
    "clipboard",
    "downloads",
    "file_system",
    "autoplay",
    "local_fonts",
    "midi",
    "window_management",
];

#[cfg(windows)]
fn site_permission_kind(key: &str) -> Option<Wv2PermKind> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ, COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE,
        COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION, COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
        COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
        COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS, COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
        COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT,
    };
    Some(match key {
        "microphone" => COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        "camera" => COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        "geolocation" => COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
        "notifications" => COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
        "sensors" => COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
        "clipboard" => COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
        "downloads" => COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
        "file_system" => COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE,
        "autoplay" => COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY,
        "local_fonts" => COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS,
        "midi" => COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
        "window_management" => COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT,
        _ => return None,
    })
}

#[cfg(windows)]
fn site_permission_key(kind: Wv2PermKind) -> Option<&'static str> {
    SITE_PERMISSION_KEYS
        .iter()
        .copied()
        .find(|key| site_permission_kind(key) == Some(kind))
}

#[cfg(windows)]
fn site_permission_state(value: &str) -> Wv2PermState {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
        COREWEBVIEW2_PERMISSION_STATE_DENY,
    };
    match value {
        "allow" => COREWEBVIEW2_PERMISSION_STATE_ALLOW,
        "block" => COREWEBVIEW2_PERMISSION_STATE_DENY,
        _ => COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
    }
}

#[cfg(windows)]
fn permission_asks_by_default(key: &str) -> bool {
    matches!(key, "microphone" | "camera" | "notifications" | "auto_pip")
}

#[cfg(windows)]
fn permission_action<'a>(
    strict: bool,
    site_permissions: &'a config::SitePermissionMap,
    default_permissions: &'a config::SitePermissions,
    origin: &str,
    key: &str,
) -> &'a str {
    site_permissions
        .get(origin)
        .and_then(|p| p.get_explicit(key))
        .filter(|s| *s == "allow" || *s == "block")
        .or_else(|| {
            default_permissions
                .get_explicit(key)
                .filter(|s| *s == "allow" || *s == "block")
        })
        .unwrap_or(if strict && !permission_asks_by_default(key) {
            "block"
        } else {
            "ask"
        })
}

#[cfg(windows)]
struct PermissionPolicy {
    strict: bool,
    sites: config::SitePermissionMap,
    defaults: config::SitePermissions,
}

#[cfg(windows)]
impl Default for PermissionPolicy {
    fn default() -> Self {
        Self {
            strict: true,
            sites: config::SitePermissionMap::new(),
            defaults: config::SitePermissions::default(),
        }
    }
}

#[cfg(windows)]
fn set_permission_policy(settings: &config::AppSettings) {
    PERMISSION_POLICY.with(|policy| {
        *policy.borrow_mut() = PermissionPolicy {
            strict: settings.privacy.strict_permissions,
            sites: settings.privacy.site_permissions.clone(),
            defaults: settings.privacy.default_permissions.clone(),
        };
    });
}

#[cfg(windows)]
fn current_permission_action(origin: &str, key: &str) -> String {
    PERMISSION_POLICY.with(|policy| {
        let policy = policy.borrow();
        permission_action(policy.strict, &policy.sites, &policy.defaults, origin, key).to_string()
    })
}

#[cfg(windows)]
fn normalize_webview_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{}{}", url.scheme(), host, port))
}

#[cfg(windows)]
fn site_permission_profile(
    webview: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
) -> Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_13;
    use wv2core::Interface;
    let webview13: ICoreWebView2_13 = webview.cast().ok()?;
    let profile = unsafe { webview13.Profile().ok()? };
    profile.cast().ok()
}

#[cfg(windows)]
fn pcwstr(s: &str) -> (wv2core::PCWSTR, Vec<u16>) {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    (wv2core::PCWSTR(v.as_ptr()), v)
}

#[cfg(windows)]
fn current_site_permissions(incognito: bool) -> config::SitePermissionMap {
    PERMISSION_POLICY.with(|policy| {
        let sites = &policy.borrow().sites;
        if incognito {
            without_allows(sites)
        } else {
            sites.clone()
        }
    })
}

/// Computes the `(origin, key, target_value)` mutations needed so a WebView2 profile's
/// non-default permissions match `desired` (Ventus's SQLite settings).
///
/// Fail-closed: any `http(s)` permission stored in WebView2 that is absent or `"ask"` in
/// `desired` is explicitly reset to `"ask"` (`COREWEBVIEW2_PERMISSION_STATE_DEFAULT`).
/// WebView2 profile grants are never imported back into Ventus settings.
#[cfg(windows)]
fn plan_profile_permission_sync(
    profile_entries: &[(String, String, String)],
    desired: &config::SitePermissionMap,
) -> Vec<(String, String, String)> {
    let normalized_desired: HashMap<String, &config::SitePermissions> = desired
        .iter()
        .filter_map(|(origin, perms)| normalize_webview_origin(origin).map(|norm| (norm, perms)))
        .collect();
    let mut mutations = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (raw_origin, key, current) in profile_entries {
        if !SITE_PERMISSION_KEYS.contains(&key.as_str()) {
            continue;
        }
        // Leave non-web origins (e.g. chrome-extension:// for uBOL) untouched.
        let Some(norm_origin) = normalize_webview_origin(raw_origin) else {
            continue;
        };
        seen.insert((norm_origin.clone(), key.clone()));
        let want = normalized_desired
            .get(&norm_origin)
            .and_then(|p| p.get_explicit(key))
            .filter(|v| *v == "allow" || *v == "block");
        let target = want.unwrap_or("ask");
        if target != current {
            mutations.push((raw_origin.clone(), key.clone(), target.to_string()));
        }
    }

    for (norm_origin, perms) in &normalized_desired {
        for key in SITE_PERMISSION_KEYS {
            let Some(want) = perms
                .get_explicit(key)
                .filter(|v| *v == "allow" || *v == "block")
            else {
                continue;
            };
            if !seen.contains(&(norm_origin.clone(), key.to_string())) {
                mutations.push((norm_origin.clone(), key.to_string(), want.to_string()));
            }
        }
    }

    mutations
}

#[cfg(windows)]
fn set_profile_permission_state(
    profile: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4,
    origin: &str,
    key: &str,
    value: &str,
) {
    use webview2_com::SetPermissionStateCompletedHandler;
    let Some(kind) = site_permission_kind(key) else {
        return;
    };
    let state = site_permission_state(value);
    let (origin_ptr, _origin_buf) = pcwstr(origin);
    let origin_log = origin.to_string();
    let key_log = key.to_string();
    let handler = SetPermissionStateCompletedHandler::create(Box::new(move |err| {
        if let Err(e) = err {
            tracing::warn!(
                target: "ventus::permissions",
                origin = %origin_log,
                key = %key_log,
                error = %e,
                "permission state update failed"
            );
        }
        Ok(())
    }));
    if let Err(e) = unsafe { profile.SetPermissionState(kind, origin_ptr, state, &handler) } {
        tracing::warn!(
            target: "ventus::permissions",
            origin = %origin,
            key = %key,
            error = %e,
            "permission state update call failed"
        );
    }
}

#[cfg(windows)]
fn apply_profile_site_permissions(
    profile: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4,
    site_permissions: &config::SitePermissionMap,
) {
    for (origin, perms) in site_permissions {
        for key in SITE_PERMISSION_KEYS {
            let Some(value) = perms.get_explicit(key) else {
                continue;
            };
            set_profile_permission_state(profile, origin, key, value);
        }
    }
}

#[cfg(windows)]
fn reconcile_profile_site_permissions(wv: &WebView, incognito: bool) {
    use webview2_com::GetNonDefaultPermissionSettingsCompletedHandler;
    use wv2core::PWSTR;

    let controller = wv.controller();
    let Ok(webview) = (unsafe { controller.CoreWebView2() }) else {
        return;
    };
    let Some(profile) = site_permission_profile(&webview) else {
        return;
    };
    let profile_cb = profile.clone();
    let handler = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
        move |err, collection| {
            // Read the latest in-memory policy on callback so rapid permission edits
            // cannot be overwritten by an older async reconcile.
            let desired = current_site_permissions(incognito);
            let Some(collection) = (match (err, collection) {
                (Ok(()), Some(collection)) => Some(collection),
                (Err(e), _) => {
                    tracing::warn!(
                        target: "ventus::permissions",
                        incognito,
                        error = %e,
                        "failed to enumerate WebView2 profile permissions; falling back to apply-only"
                    );
                    None
                }
                (Ok(()), None) => {
                    tracing::warn!(
                        target: "ventus::permissions",
                        incognito,
                        "WebView2 returned empty permission collection; falling back to apply-only"
                    );
                    None
                }
            }) else {
                apply_profile_site_permissions(&profile_cb, &desired);
                return Ok(());
            };
            let mut count = 0u32;
            if let Err(e) = unsafe { collection.Count(&mut count) } {
                tracing::warn!(
                    target: "ventus::permissions",
                    incognito,
                    error = %e,
                    "failed to read WebView2 permission collection count; falling back to apply-only"
                );
                apply_profile_site_permissions(&profile_cb, &desired);
                return Ok(());
            }
            if !incognito {
                REGULAR_PROFILE_PERMISSIONS_SYNCED.with(|synced| synced.set(true));
            }
            let mut existing = Vec::with_capacity(count as usize);
            unsafe {
                for i in 0..count {
                    let Ok(setting) = collection.GetValueAtIndex(i) else {
                        continue;
                    };
                    let mut kind = Default::default();
                    let mut state = Default::default();
                    let mut ptr = PWSTR::null();
                    if setting.PermissionKind(&mut kind).is_err()
                        || setting.PermissionState(&mut state).is_err()
                        || setting.PermissionOrigin(&mut ptr).is_err()
                    {
                        continue;
                    }
                    let origin = take_pwstr(ptr);
                    let Some(key) = site_permission_key(kind) else {
                        continue;
                    };
                    let Some(state_name) = ["allow", "block"]
                        .into_iter()
                        .find(|v| site_permission_state(v) == state)
                    else {
                        continue;
                    };
                    existing.push((origin, key.to_string(), state_name.to_string()));
                }
            }
            let mutations = plan_profile_permission_sync(&existing, &desired);
            if !mutations.is_empty() {
                let cleared = mutations.iter().filter(|(_, _, v)| v == "ask").count();
                let updated = mutations.len() - cleared;
                tracing::info!(
                    target: "ventus::permissions",
                    incognito,
                    cleared,
                    updated,
                    "reconciled WebView2 profile permissions"
                );
            }
            for (origin, key, value) in mutations {
                set_profile_permission_state(&profile_cb, &origin, &key, &value);
            }
            Ok(())
        },
    ));
    if let Err(e) = unsafe { profile.GetNonDefaultPermissionSettings(&handler) } {
        tracing::warn!(
            target: "ventus::permissions",
            incognito,
            error = %e,
            "GetNonDefaultPermissionSettings call failed; falling back to apply-only"
        );
        let desired = current_site_permissions(incognito);
        apply_profile_site_permissions(&profile, &desired);
    }
}

#[cfg(windows)]
fn sync_live_profile_permissions(
    chrome: &WebView,
    content_views: &HashMap<String, WebView>,
    state: &AppState,
) {
    reconcile_profile_site_permissions(chrome, false);
    if let Some((_, incognito_view)) = content_views
        .iter()
        .find(|(id, _)| state.tab_manager.tab_is_incognito(id))
    {
        reconcile_profile_site_permissions(incognito_view, true);
    }
}

#[cfg(windows)]
fn attach_permission_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
    incognito: bool,
) {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2, ICoreWebView2PermissionRequestedEventArgs3,
            COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
        },
        PermissionRequestedEventHandler,
    };
    use wv2core::{Interface, PWSTR};

    let controller = wv.controller();
    let webview: ICoreWebView2 = unsafe {
        match controller.CoreWebView2() {
            Ok(wv) => wv,
            Err(_) => return,
        }
    };
    if incognito {
        reconcile_profile_site_permissions(wv, true);
    } else if !REGULAR_PROFILE_PERMISSIONS_SYNCED.with(|synced| synced.get()) {
        reconcile_profile_site_permissions(wv, false);
    }

    let handler = PermissionRequestedEventHandler::create(Box::new(move |_sender, args| {
        let Some(args) = args else {
            return Ok(());
        };
        unsafe {
            let can_resolve_temporarily = args
                .cast::<ICoreWebView2PermissionRequestedEventArgs3>()
                .and_then(|args| args.SetSavesInProfile(false))
                .is_ok();
            let mut kind = Default::default();
            args.PermissionKind(&mut kind)?;
            let Some(key) = site_permission_key(kind) else {
                return Ok(());
            };
            let mut ptr = PWSTR::null();
            args.Uri(&mut ptr)?;
            let origin = normalize_webview_origin(&take_pwstr(ptr)).unwrap_or_default();
            if !origin.is_empty() {
                let _ = proxy.send_event(AppEvent::PermissionRequested {
                    origin: origin.clone(),
                    key: key.to_string(),
                });
            }
            let mut action = current_permission_action(&origin, key);
            if incognito && key == "notifications" {
                // Like Chromium, Incognito never grants web notifications so private sites
                // cannot leave entries in Windows Action Center or on-disk icon caches.
                action = "block".to_string();
            } else if incognito && action == "allow" {
                action = "ask".to_string();
            }
            if action == "allow" {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW)?;
            } else if action == "block" {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
            } else if origin.is_empty() {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
            } else if !can_resolve_temporarily {
                // Older runtimes can show their native prompt for an "ask" policy.
                return Ok(());
            } else if let Ok(deferral) = args.GetDeferral() {
                let id = uuid::Uuid::new_v4().to_string();
                let created = PERMISSION_DEFERRALS.with(|pending| {
                    let mut pending = pending.borrow_mut();
                    let request = (deferral, args.clone());
                    if let Some(group) = pending.values_mut().find(|group| {
                        group.tab_id == tab_id && group.origin == origin && group.key == key
                    }) {
                        group.requests.push(request);
                        return false;
                    }
                    pending.insert(id.clone(), PendingPermission {
                        tab_id: tab_id.clone(),
                        origin: origin.clone(),
                        key: key.to_owned(),
                        requests: vec![request],
                    });
                    true
                });
                if created && proxy.send_event(AppEvent::PermissionPrompt {
                    id: id.clone(),
                    tab_id: tab_id.clone(),
                    origin,
                    key: key.to_owned(),
                }).is_err() {
                    resolve_permission(&id, false);
                }
            } else {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
            }
        }
        Ok(())
    }));

    let mut token = Default::default();
    unsafe {
        let _ = webview.add_PermissionRequested(&handler, &mut token);
    }
}

#[cfg(windows)]
thread_local! {
    static DOWNLOAD_OPS: std::cell::RefCell<HashMap<String, NativeDownload>> =
        std::cell::RefCell::new(HashMap::new());

    static PENDING_DOWNLOADS: std::cell::RefCell<HashMap<String, PendingDownload>> =
        std::cell::RefCell::new(HashMap::new());

    static ACCEL_DOWNLOADS: std::cell::RefCell<
        HashMap<String, crate::browser::accel_download::AccelControl>,
    > = std::cell::RefCell::new(HashMap::new());

    /// Closed tabs and popups kept alive because WebView2 ends a download with its WebView.
    static PARKED_VIEWS: std::cell::RefCell<Vec<(String, Box<dyn std::any::Any>)>> =
        const { std::cell::RefCell::new(Vec::new()) };

    static PERMISSION_DEFERRALS: std::cell::RefCell<HashMap<String, PendingPermission>> =
        std::cell::RefCell::new(HashMap::new());

    static PERMISSION_POLICY: std::cell::RefCell<PermissionPolicy> =
        std::cell::RefCell::new(PermissionPolicy::default());

    static REGULAR_PROFILE_PERMISSIONS_SYNCED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
struct PendingPermission {
    tab_id: String,
    origin: String,
    key: String,
    requests: Vec<(
        webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
        webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2PermissionRequestedEventArgs,
    )>,
}

#[cfg(windows)]
fn permission_request_tab(id: &str) -> Option<String> {
    PERMISSION_DEFERRALS.with(|pending| pending.borrow().get(id).map(|group| group.tab_id.clone()))
}

/// Like Chromium, Incognito keeps the regular profile's "block" but asks again where it allows.
#[cfg(windows)]
fn without_allows(site_permissions: &config::SitePermissionMap) -> config::SitePermissionMap {
    let mut map = site_permissions.clone();
    for perms in map.values_mut() {
        for key in SITE_PERMISSION_KEYS {
            if perms.get_explicit(key) == Some("allow") {
                perms.set(key, "ask");
            }
        }
    }
    map
}

#[cfg(windows)]
fn permission_request_matches(id: &str, origin: &str, key: &str) -> bool {
    PERMISSION_DEFERRALS.with(|pending| {
        pending.borrow().get(id).is_some_and(|group| group.origin == origin && group.key == key)
    })
}

#[cfg(windows)]
fn dismiss_tab_permissions(tab_id: &str, chrome: &WebView) {
    let ids: Vec<_> = PERMISSION_DEFERRALS.with(|pending| {
        pending.borrow().iter().filter(|(_, group)| group.tab_id == tab_id)
            .map(|(id, _)| id.clone()).collect()
    });
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        resolve_permission(id, false);
    }
    let _ = chrome.evaluate_script(&format!(
        "window.__neura?.forgetPermissionPrompts({})",
        serde_json::json!(ids)
    ));
}

#[cfg(windows)]
fn resolve_permission(id: &str, allow: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
    };
    let Some(group) = PERMISSION_DEFERRALS.with(|pending| pending.borrow_mut().remove(id)) else {
        return;
    };
    let state = if allow {
        COREWEBVIEW2_PERMISSION_STATE_ALLOW
    } else {
        COREWEBVIEW2_PERMISSION_STATE_DENY
    };
    for (deferral, args) in group.requests {
        unsafe {
            let _ = args.SetState(state);
            let _ = deferral.Complete();
        }
    }
}

#[cfg(all(test, windows))]
mod incognito_permission_tests {
    #[test]
    fn incognito_inherits_blocks_but_not_allows() {
        let mut perms = crate::config::SitePermissions::default();
        perms.set("camera", "allow");
        perms.set("microphone", "block");
        let mut map = crate::config::SitePermissionMap::new();
        map.insert("https://meet.example".into(), perms);
        let private = super::without_allows(&map);
        let site = &private["https://meet.example"];
        assert_eq!(site.get_explicit("camera"), Some("ask"));
        assert_eq!(site.get_explicit("microphone"), Some("block"));
        assert_eq!(map["https://meet.example"].get_explicit("camera"), Some("allow"));
    }

    #[test]
    fn profile_sync_fail_closed_clears_stale_grants_and_preserves_non_web_origins() {
        let profile_entries = vec![
            (
                "https://web.whatsapp.com/".to_string(),
                "notifications".to_string(),
                "allow".to_string(),
            ),
            (
                "https://meet.example".to_string(),
                "camera".to_string(),
                "allow".to_string(),
            ),
            (
                "https://chat.example".to_string(),
                "microphone".to_string(),
                "allow".to_string(),
            ),
            (
                "chrome-extension://abcdef".to_string(),
                "notifications".to_string(),
                "allow".to_string(),
            ),
        ];
        let mut desired = crate::config::SitePermissionMap::new();
        let mut meet = crate::config::SitePermissions::default();
        meet.set("camera", "allow");
        meet.set("notifications", "allow");
        desired.insert("https://meet.example".into(), meet);
        let mut chat = crate::config::SitePermissions::default();
        chat.set("microphone", "block");
        desired.insert("https://chat.example".into(), chat);

        let mutations = super::plan_profile_permission_sync(&profile_entries, &desired);
        // Stale web.whatsapp.com grant not in Ventus settings -> reset to default ("ask")
        // using the exact raw origin string WebView2 reported.
        assert!(mutations.contains(&(
            "https://web.whatsapp.com/".to_string(),
            "notifications".to_string(),
            "ask".to_string()
        )));
        // Changed rule (allow -> block) -> updated.
        assert!(mutations.contains(&(
            "https://chat.example".to_string(),
            "microphone".to_string(),
            "block".to_string()
        )));
        // Missing desired rule -> added.
        assert!(mutations.contains(&(
            "https://meet.example".to_string(),
            "notifications".to_string(),
            "allow".to_string()
        )));
        // Already matching rule (meet camera=allow) -> untouched.
        assert!(!mutations
            .iter()
            .any(|(o, k, _)| o == "https://meet.example" && k == "camera"));
        // Non-web origin (uBOL extension) -> never touched.
        assert!(!mutations
            .iter()
            .any(|(o, _, _)| o.starts_with("chrome-extension://")));
    }

    #[test]
    fn profile_sync_normalizes_desired_keys_and_handles_explicit_ask() {
        let profile_entries = vec![
            (
                "https://meet.example".to_string(),
                "camera".to_string(),
                "allow".to_string(),
            ),
            (
                "https://docs.example/".to_string(),
                "notifications".to_string(),
                "allow".to_string(),
            ),
        ];
        let mut desired = crate::config::SitePermissionMap::new();
        let mut meet = crate::config::SitePermissions::default();
        meet.set("camera", "allow");
        // Unnormalized desired key must match normalized profile entry instead of wiping it.
        desired.insert("https://MEET.EXAMPLE/".into(), meet);

        let mut docs = crate::config::SitePermissions::default();
        docs.set("notifications", "ask"); // explicit "ask" clears existing grant
        docs.set("camera", "ask"); // explicit "ask" absent from profile is a no-op
        desired.insert("https://docs.example".into(), docs);

        let mutations = super::plan_profile_permission_sync(&profile_entries, &desired);
        assert_eq!(
            mutations,
            vec![(
                "https://docs.example/".to_string(),
                "notifications".to_string(),
                "ask".to_string(),
            )]
        );
    }
}
