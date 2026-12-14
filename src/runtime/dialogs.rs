// Custom Ventus handling for native WebView2 dialogs:
// - External protocol launch (`ICoreWebView2_18::LaunchingExternalUriScheme`)
// - JavaScript dialogs (`ICoreWebView2::ScriptDialogOpening`)
// - HTTP Basic / Digest / NTLM / Proxy authentication (`ICoreWebView2_10::BasicAuthenticationRequested`)

const MAX_DIALOG_MESSAGE_CHARS: usize = 2000;
const MAX_DIALOG_DEFAULT_CHARS: usize = 1000;
const MAX_DIALOG_LABEL_CHARS: usize = 200;
const MAX_DIALOG_REALM_CHARS: usize = 160;
const MAX_EXTERNAL_URI_BYTES: usize = 4096;

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn sanitize_dialog_text(raw: &str, allow_newlines: bool, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut count = 0usize;
    let mut truncated = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if is_bidi_control(c) {
            continue;
        }
        let mapped = if c == '\r' {
            if allow_newlines {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '\n'
            } else {
                ' '
            }
        } else if c == '\n' || c == '\t' {
            if allow_newlines {
                c
            } else {
                ' '
            }
        } else if c.is_control() {
            continue;
        } else {
            c
        };
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(mapped);
        count += 1;
    }
    let result = if allow_newlines {
        out
    } else {
        out.trim().to_owned()
    };
    if truncated {
        format!("{result}…")
    } else {
        result
    }
}

/// Validates an external URI before prompting or handing it to Windows `ShellExecuteExW`.
/// Returns `(lowercase_scheme, trimmed_uri)` when safe and syntactically valid.
fn validate_external_uri(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_EXTERNAL_URI_BYTES
        || trimmed
            .chars()
            .any(|c| c.is_control() || is_bidi_control(c))
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if crate::browser::trust::protocol_scheme_denied(&scheme) {
        return None;
    }
    Some((scheme, trimmed.to_owned()))
}

/// Parses an RFC 7235 `WWW-Authenticate` / `Proxy-Authenticate` challenge string into
/// `(auth_scheme, sanitized_realm)`.
fn parse_auth_challenge(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("Basic".to_owned(), String::new());
    }
    let scheme = trimmed
        .split_whitespace()
        .next()
        .map(|s| sanitize_dialog_text(s, false, 32))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Basic".to_owned());

    let lower = trimmed.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search_from = 0usize;
    let mut realm = String::new();
    while let Some(rel) = lower[search_from..].find("realm=") {
        let idx = search_from + rel;
        let boundary_ok = idx == 0 || matches!(bytes[idx - 1], b' ' | b'\t' | b',' | b';');
        if boundary_ok {
            let value_part = &trimmed[idx + "realm=".len()..];
            let mut chars = value_part.chars();
            if chars.next() == Some('"') {
                let mut escaped = false;
                for c in chars {
                    if escaped {
                        realm.push(c);
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == '"' {
                        break;
                    } else {
                        realm.push(c);
                    }
                }
            } else {
                for c in value_part.chars() {
                    if c == ',' || c == ';' || c.is_whitespace() {
                        break;
                    }
                    realm.push(c);
                }
            }
            break;
        }
        search_from = idx + 1;
    }
    (
        scheme,
        sanitize_dialog_text(&realm, false, MAX_DIALOG_REALM_CHARS),
    )
}

fn format_dialog_origin(raw: &str) -> String {
    if let Some(origin) = crate::browser::trust::origin(raw) {
        return sanitize_dialog_text(&origin, false, MAX_DIALOG_LABEL_CHARS);
    }
    let trimmed = sanitize_dialog_text(raw, false, MAX_DIALOG_LABEL_CHARS);
    if trimmed.is_empty() || trimmed == "null" || trimmed.eq_ignore_ascii_case("about:blank") {
        "This page".to_owned()
    } else {
        trimmed
    }
}

fn format_host_port(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

#[cfg(windows)]
thread_local! {
    static ACTIVE_DIALOG_CONTEXT: std::cell::RefCell<(Option<String>, Option<String>)> =
        const { std::cell::RefCell::new((None, None)) };

    static PENDING_EXTERNAL_PROTOCOLS: std::cell::RefCell<HashMap<String, PendingExternalProtocol>> =
        std::cell::RefCell::new(HashMap::new());

    static PENDING_SCRIPT_DIALOGS: std::cell::RefCell<HashMap<String, PendingScriptDialog>> =
        std::cell::RefCell::new(HashMap::new());

    static JS_DIALOG_STATES: std::cell::RefCell<HashMap<String, JsDialogTabState>> =
        std::cell::RefCell::new(HashMap::new());

    static PENDING_BASIC_AUTH: std::cell::RefCell<HashMap<String, PendingBasicAuth>> =
        std::cell::RefCell::new(HashMap::new());
}

#[cfg(windows)]
#[derive(Default)]
struct JsDialogTabState {
    count: u32,
    suppressed: bool,
}

#[cfg(windows)]
struct PendingExternalProtocol {
    tab_id: String,
    uri: String,
    origin: Option<String>,
    scheme: String,
    can_remember: bool,
}

#[cfg(windows)]
struct PendingScriptDialog {
    tab_id: String,
    kind: String,
    is_beforeunload: bool,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ScriptDialogOpeningEventArgs,
}

#[cfg(windows)]
struct PendingBasicAuth {
    tab_id: String,
    deferral: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2BasicAuthenticationRequestedEventArgs,
}

#[cfg(windows)]
fn sync_active_dialog_context(state: &AppState) {
    let active_tab = state.tab_manager.active_tab_id.clone();
    let active_panel = if state.app_sidebar_open {
        state.app_panel_active.as_deref().map(app_panel_id)
    } else {
        None
    };
    ACTIVE_DIALOG_CONTEXT.with(|ctx| {
        *ctx.borrow_mut() = (active_tab, active_panel);
    });
}

#[cfg(windows)]
fn is_tab_active_for_dialog(tab_id: &str) -> bool {
    ACTIVE_DIALOG_CONTEXT.with(|ctx| {
        let (tab, panel) = &*ctx.borrow();
        tab.as_deref() == Some(tab_id) || panel.as_deref() == Some(tab_id)
    })
}

#[cfg(windows)]
fn query_assoc_string(
    flags: windows::Win32::UI::Shell::ASSOCF,
    kind: windows::Win32::UI::Shell::ASSOCSTR,
    scheme: &str,
) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Shell::AssocQueryStringW;

    let mut wide: Vec<u16> = scheme.encode_utf16().collect();
    wide.push(0);
    let mut len: u32 = 0;
    let hr = unsafe {
        AssocQueryStringW(
            flags,
            kind,
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PWSTR::null(),
            &mut len,
        )
    };
    if hr.is_err() || len == 0 || len > 2048 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let hr = unsafe {
        AssocQueryStringW(
            flags,
            kind,
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    if hr.is_err() {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..nul]);
    let clean = sanitize_dialog_text(&text, false, 120);
    (!clean.is_empty()).then_some(clean)
}

/// Queries the Windows protocol registry (`ASSOCF_IS_PROTOCOL`) for the human-readable
/// application name registered to handle `scheme`. Returns `None` if no OS handler exists.
#[cfg(windows)]
fn query_protocol_app_name(scheme: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{
        ASSOCF, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_IS_PROTOCOL, ASSOCSTR_COMMAND,
        ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME,
    };
    let flags = ASSOCF(ASSOCF_IS_PROTOCOL.0 | ASSOCF_INIT_IGNOREUNKNOWN.0);
    if let Some(name) = query_assoc_string(flags, ASSOCSTR_FRIENDLYAPPNAME, scheme) {
        return Some(name);
    }
    if let Some(exe) = query_assoc_string(flags, ASSOCSTR_EXECUTABLE, scheme) {
        if let Some(stem) = std::path::Path::new(&exe)
            .file_stem()
            .and_then(|s| s.to_str())
        {
            let clean = sanitize_dialog_text(stem, false, 120);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        return Some(exe);
    }
    if query_assoc_string(flags, ASSOCSTR_COMMAND, scheme).is_some() {
        return Some(sanitize_dialog_text(scheme, false, 64));
    }
    None
}

#[cfg(windows)]
fn launch_external_uri_os(uri: &str) -> bool {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let Some((scheme, valid_uri)) = validate_external_uri(uri) else {
        tracing::warn!(target: "ventus::dialogs", "refused invalid external URI before ShellExecuteExW");
        return false;
    };
    let mut wide_uri: Vec<u16> = valid_uri.encode_utf16().collect();
    wide_uri.push(0);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(wide_uri.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => {
            tracing::info!(target: "ventus::dialogs", scheme = %scheme, "launched external protocol URI");
            true
        }
        Err(err) => {
            tracing::warn!(target: "ventus::dialogs", scheme = %scheme, error = %err, "ShellExecuteExW failed for external protocol");
            false
        }
    }
}

#[cfg(windows)]
fn handle_external_protocol_for_tab(
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2LaunchingExternalUriSchemeEventArgs,
    policy: &crate::browser::trust::Shared,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: &str,
    private: bool,
) -> wv2core::Result<()> {
    use wv2core::PWSTR;

    unsafe {
        let mut ptr = PWSTR::null();
        if args.Uri(&mut ptr).is_err() {
            return args.SetCancel(true);
        }
        let raw_uri = take_pwstr(ptr);
        let Some((scheme, valid_uri)) = validate_external_uri(&raw_uri) else {
            return args.SetCancel(true);
        };

        let mut origin_ptr = PWSTR::null();
        let from = if args.InitiatingOrigin(&mut origin_ptr).is_ok() {
            take_pwstr(origin_ptr)
        } else {
            String::new()
        };
        let mut gesture = Default::default();
        let _ = args.IsUserInitiated(&mut gesture);
        let user_initiated = gesture.as_bool();

        // Always cancel WebView2's built-in dialog so Ventus owns the prompt & launch.
        // No deferral is required because we invoke ShellExecuteExW ourselves on user approval.
        args.SetCancel(true)?;

        let (blocked, always_allowed) = {
            let guard = policy.lock().unwrap();
            let blocked = guard.protocol_blocked(&from, &scheme, user_initiated);
            let allowed =
                !private && user_initiated && guard.is_protocol_always_allowed(&from, &scheme);
            (blocked, allowed)
        };
        if blocked {
            tracing::info!(target: "ventus::dialogs", scheme = %scheme, "external protocol blocked by site trust policy");
            return Ok(());
        }

        // Verify an OS handler exists before prompting or launching.
        let Some(app_name) = query_protocol_app_name(&scheme) else {
            tracing::debug!(target: "ventus::dialogs", scheme = %scheme, "external protocol has no registered OS handler");
            return Ok(());
        };

        if always_allowed {
            let _ = launch_external_uri_os(&valid_uri);
            return Ok(());
        }

        // Anti-flood: allow at most one pending external protocol prompt per tab.
        let already_pending = PENDING_EXTERNAL_PROTOCOLS.with(|pending| {
            pending
                .borrow()
                .values()
                .any(|entry| entry.tab_id == tab_id)
        });
        if already_pending {
            tracing::debug!(target: "ventus::dialogs", tab = %tab_id, scheme = %scheme, "dropped flooded external protocol request");
            return Ok(());
        }

        let trustworthy_origin = crate::browser::trust::is_origin_trustworthy_for_protocol(&from);
        let can_remember = !private && trustworthy_origin.is_some();
        let display_origin = format_dialog_origin(&from);
        let id = uuid::Uuid::new_v4().to_string();

        PENDING_EXTERNAL_PROTOCOLS.with(|pending| {
            pending.borrow_mut().insert(
                id.clone(),
                PendingExternalProtocol {
                    tab_id: tab_id.to_owned(),
                    uri: valid_uri,
                    origin: trustworthy_origin.clone(),
                    scheme: scheme.clone(),
                    can_remember,
                },
            );
        });

        if proxy
            .send_event(AppEvent::ExternalProtocolPrompt {
                id: id.clone(),
                tab_id: tab_id.to_owned(),
                origin: trustworthy_origin.unwrap_or_default(),
                display_origin,
                scheme,
                app_name,
                can_remember,
            })
            .is_err()
        {
            PENDING_EXTERNAL_PROTOCOLS.with(|pending| {
                pending.borrow_mut().remove(&id);
            });
        }
    }
    Ok(())
}

#[cfg(windows)]
fn attach_native_dialog_handlers(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
) {
    use webview2_com::{
        BasicAuthenticationRequestedEventHandler,
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_10, COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT,
            COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD, COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM,
            COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT,
        },
        ScriptDialogOpeningEventHandler,
    };
    use wv2core::{Interface, PWSTR};

    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        return;
    };

    // 1. JavaScript dialogs (alert / confirm / prompt / beforeunload)
    let default_disabled = unsafe {
        core.Settings()
            .and_then(|settings| settings.SetAreDefaultScriptDialogsEnabled(false))
            .is_ok()
    };
    if default_disabled {
        let proxy_js = proxy.clone();
        let tab_js = tab_id.clone();
        let js_handler = ScriptDialogOpeningEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            unsafe {
                let mut kind_raw = Default::default();
                args.Kind(&mut kind_raw)?;
                let kind = if kind_raw == COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT {
                    "alert"
                } else if kind_raw == COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM {
                    "confirm"
                } else if kind_raw == COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT {
                    "prompt"
                } else if kind_raw == COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD {
                    "beforeunload"
                } else {
                    "alert"
                };
                let is_beforeunload = kind == "beforeunload";

                // Chromium behavior: suppress subsequent dialogs if the user checked suppress,
                // and suppress non-beforeunload dialogs from inactive/background tabs.
                if !is_beforeunload {
                    let suppressed = JS_DIALOG_STATES
                        .with(|states| states.borrow().get(&tab_js).is_some_and(|s| s.suppressed));
                    if suppressed || !is_tab_active_for_dialog(&tab_js) {
                        return Ok(());
                    }
                }

                let Ok(deferral) = args.GetDeferral() else {
                    return Ok(());
                };

                let can_suppress = if is_beforeunload {
                    false
                } else {
                    JS_DIALOG_STATES.with(|states| {
                        let mut map = states.borrow_mut();
                        let entry = map.entry(tab_js.clone()).or_default();
                        entry.count = entry.count.saturating_add(1);
                        entry.count >= 2
                    })
                };

                let mut uri_ptr = PWSTR::null();
                let raw_uri = if args.Uri(&mut uri_ptr).is_ok() {
                    take_pwstr(uri_ptr)
                } else {
                    String::new()
                };
                let origin = format_dialog_origin(&raw_uri);

                // Chromium ignores custom beforeunload text to prevent scam retention dialogs.
                let message = if is_beforeunload {
                    String::new()
                } else {
                    let mut msg_ptr = PWSTR::null();
                    let raw_msg = if args.Message(&mut msg_ptr).is_ok() {
                        take_pwstr(msg_ptr)
                    } else {
                        String::new()
                    };
                    sanitize_dialog_text(&raw_msg, true, MAX_DIALOG_MESSAGE_CHARS)
                };

                let default_text = if kind == "prompt" {
                    let mut def_ptr = PWSTR::null();
                    let raw_def = if args.DefaultText(&mut def_ptr).is_ok() {
                        take_pwstr(def_ptr)
                    } else {
                        String::new()
                    };
                    sanitize_dialog_text(&raw_def, false, MAX_DIALOG_DEFAULT_CHARS)
                } else {
                    String::new()
                };

                let id = uuid::Uuid::new_v4().to_string();
                PENDING_SCRIPT_DIALOGS.with(|pending| {
                    pending.borrow_mut().insert(
                        id.clone(),
                        PendingScriptDialog {
                            tab_id: tab_js.clone(),
                            kind: kind.to_owned(),
                            is_beforeunload,
                            deferral,
                            args: args.clone(),
                        },
                    );
                });

                if proxy_js
                    .send_event(AppEvent::ScriptDialogPrompt {
                        id: id.clone(),
                        tab_id: tab_js.clone(),
                        kind: kind.to_owned(),
                        origin,
                        message,
                        default_text,
                        can_suppress,
                    })
                    .is_err()
                {
                    resolve_script_dialog(&id, false, "", false);
                }
            }
            Ok(())
        }));
        let mut token = Default::default();
        if let Err(e) = unsafe { core.add_ScriptDialogOpening(&js_handler, &mut token) } {
            tracing::warn!(target: "ventus::dialogs", error = %e, "could not attach ScriptDialogOpening handler");
        }
    }

    // 2. HTTP Basic / Digest / NTLM / Proxy Authentication
    if let Ok(core10) = core.cast::<ICoreWebView2_10>() {
        let proxy_auth = proxy;
        let tab_auth = tab_id;
        let auth_handler =
            BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                unsafe {
                    let Ok(deferral) = args.GetDeferral() else {
                        let _ = args.SetCancel(true);
                        return Ok(());
                    };
                    let mut uri_ptr = PWSTR::null();
                    let raw_uri = if args.Uri(&mut uri_ptr).is_ok() {
                        take_pwstr(uri_ptr)
                    } else {
                        String::new()
                    };
                    let mut challenge_ptr = PWSTR::null();
                    let raw_challenge = if args.Challenge(&mut challenge_ptr).is_ok() {
                        take_pwstr(challenge_ptr)
                    } else {
                        String::new()
                    };
                    let (scheme, realm) = parse_auth_challenge(&raw_challenge);
                    let parsed = url::Url::parse(&raw_uri).ok();
                    let is_http = parsed
                        .as_ref()
                        .is_some_and(|u| u.scheme().eq_ignore_ascii_case("http"));
                    let origin = parsed
                        .as_ref()
                        .and_then(|u| crate::browser::trust::origin(u.as_str()))
                        .unwrap_or_else(|| format_dialog_origin(&raw_uri));
                    let host = parsed
                        .as_ref()
                        .map(format_host_port)
                        .filter(|h| !h.is_empty())
                        .map(|h| sanitize_dialog_text(&h, false, MAX_DIALOG_LABEL_CHARS))
                        .unwrap_or_else(|| origin.clone());
                    let is_proxy = raw_challenge.to_ascii_lowercase().contains("proxy");

                    let id = uuid::Uuid::new_v4().to_string();
                    PENDING_BASIC_AUTH.with(|pending| {
                        pending.borrow_mut().insert(
                            id.clone(),
                            PendingBasicAuth {
                                tab_id: tab_auth.clone(),
                                deferral,
                                args: args.clone(),
                            },
                        );
                    });

                    if proxy_auth
                        .send_event(AppEvent::BasicAuthPrompt {
                            id: id.clone(),
                            tab_id: tab_auth.clone(),
                            origin,
                            host,
                            realm,
                            scheme,
                            is_http,
                            is_proxy,
                        })
                        .is_err()
                    {
                        resolve_basic_auth(&id, false, "", "");
                    }
                }
                Ok(())
            }));
        let mut token = Default::default();
        if let Err(e) =
            unsafe { core10.add_BasicAuthenticationRequested(&auth_handler, &mut token) }
        {
            tracing::warn!(target: "ventus::dialogs", error = %e, "could not attach BasicAuthenticationRequested handler");
        }
    }
}

#[cfg(windows)]
fn resolve_external_protocol(
    id: &str,
    open: bool,
    always_allow: bool,
    state: &mut AppState,
    chrome: &WebView,
) {
    let Some(pending) = PENDING_EXTERNAL_PROTOCOLS.with(|map| map.borrow_mut().remove(id)) else {
        return;
    };
    if !open {
        return;
    }
    if always_allow && pending.can_remember && !state.tab_manager.tab_is_incognito(&pending.tab_id)
    {
        if let Some(origin) = pending.origin.as_deref() {
            let rule = format!("{origin} {}", pending.scheme);
            if let Err(err) = state.remember_always_allow_protocol(&rule, chrome) {
                tracing::warn!(target: "ventus::dialogs", error = %err, "could not persist always-allow protocol rule");
            }
        }
    }
    let _ = launch_external_uri_os(&pending.uri);
}

#[cfg(windows)]
fn resolve_script_dialog(id: &str, accept: bool, result_text: &str, suppress: bool) {
    let Some(pending) = PENDING_SCRIPT_DIALOGS.with(|map| map.borrow_mut().remove(id)) else {
        return;
    };
    if suppress && !pending.is_beforeunload {
        JS_DIALOG_STATES.with(|states| {
            states
                .borrow_mut()
                .entry(pending.tab_id.clone())
                .or_default()
                .suppressed = true;
        });
    }
    unsafe {
        if accept {
            if pending.kind == "prompt" {
                let (ptr, _buf) = pcwstr(result_text);
                let _ = pending.args.SetResultText(ptr);
            }
            let _ = pending.args.Accept();
        }
        let _ = pending.deferral.Complete();
    }
}

#[cfg(windows)]
fn resolve_basic_auth(id: &str, submit: bool, username: &str, password: &str) {
    let Some(pending) = PENDING_BASIC_AUTH.with(|map| map.borrow_mut().remove(id)) else {
        return;
    };
    unsafe {
        // Per WebView2 docs: leaving Cancel=false with both UserName and Password empty causes
        // WebView2 to fall back to its built-in authentication dialog. Always SetCancel(true)
        // when canceling or when both fields are empty.
        if !submit || (username.is_empty() && password.is_empty()) {
            let _ = pending.args.SetCancel(true);
        } else if let Ok(resp) = pending.args.Response() {
            let (user_ptr, _user_buf) = pcwstr(username);
            let (pass_ptr, _pass_buf) = pcwstr(password);
            let _ = resp.SetUserName(user_ptr);
            let _ = resp.SetPassword(pass_ptr);
        } else {
            let _ = pending.args.SetCancel(true);
        }
        let _ = pending.deferral.Complete();
    }
}

#[cfg(windows)]
fn dismiss_tab_native_dialogs(
    tab_id: &str,
    chrome: &WebView,
    include_beforeunload: bool,
    include_basic_auth: bool,
    reset_js_suppress: bool,
) {
    let mut dismissed_ids: Vec<String> = Vec::new();

    PENDING_EXTERNAL_PROTOCOLS.with(|map| {
        let mut map = map.borrow_mut();
        let ids: Vec<_> = map
            .iter()
            .filter(|(_, p)| p.tab_id == tab_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            map.remove(&id);
            dismissed_ids.push(id);
        }
    });

    let js_ids: Vec<String> = PENDING_SCRIPT_DIALOGS.with(|map| {
        map.borrow()
            .iter()
            .filter(|(_, p)| p.tab_id == tab_id && (include_beforeunload || !p.is_beforeunload))
            .map(|(id, _)| id.clone())
            .collect()
    });
    for id in js_ids {
        resolve_script_dialog(&id, false, "", false);
        dismissed_ids.push(id);
    }

    if include_basic_auth {
        let auth_ids: Vec<String> = PENDING_BASIC_AUTH.with(|map| {
            map.borrow()
                .iter()
                .filter(|(_, p)| p.tab_id == tab_id)
                .map(|(id, _)| id.clone())
                .collect()
        });
        for id in auth_ids {
            resolve_basic_auth(&id, false, "", "");
            dismissed_ids.push(id);
        }
    }

    if reset_js_suppress {
        JS_DIALOG_STATES.with(|states| {
            states.borrow_mut().remove(tab_id);
        });
    }

    if !dismissed_ids.is_empty() {
        let _ = chrome.evaluate_script(&format!(
            "window.__neura?.forgetNativeDialogs({})",
            serde_json::json!(dismissed_ids)
        ));
    }
}

#[cfg(windows)]
fn dismiss_tab_js_dialogs_on_switch(tab_id: &str, chrome: &WebView) {
    let js_ids: Vec<String> = PENDING_SCRIPT_DIALOGS.with(|map| {
        map.borrow()
            .iter()
            .filter(|(_, p)| p.tab_id == tab_id && !p.is_beforeunload)
            .map(|(id, _)| id.clone())
            .collect()
    });
    if js_ids.is_empty() {
        return;
    }
    for id in &js_ids {
        resolve_script_dialog(id, false, "", false);
    }
    let _ = chrome.evaluate_script(&format!(
        "window.__neura?.forgetNativeDialogs({})",
        serde_json::json!(js_ids)
    ));
}

#[cfg(test)]
mod dialog_tests {
    use super::*;

    #[test]
    fn external_uri_validation_blocks_dangerous_and_malformed_uris() {
        assert_eq!(
            validate_external_uri("antigravity://oauth/callback?code=123"),
            Some((
                "antigravity".to_owned(),
                "antigravity://oauth/callback?code=123".to_owned()
            ))
        );
        assert_eq!(
            validate_external_uri("mailto:hello@example.com"),
            Some(("mailto".to_owned(), "mailto:hello@example.com".to_owned()))
        );
        for bad in [
            "",
            "file:///C:/Windows/System32/cmd.exe",
            "shell:AppsFolder",
            "search-ms:query=test",
            "ms-msdt:/id%20PCWDiagnostic",
            "vbscript:msgbox(1)",
            "javascript:alert(1)",
            "antigravity://open\r\n--evil",
            "antigravity://open\0null",
            "not a uri",
        ] {
            assert!(
                validate_external_uri(bad).is_none(),
                "should reject {bad:?}"
            );
        }
        let huge = format!("antigravity://{}", "a".repeat(MAX_EXTERNAL_URI_BYTES + 10));
        assert!(validate_external_uri(&huge).is_none());
    }

    #[test]
    fn auth_challenge_parser_extracts_scheme_and_realm_safely() {
        assert_eq!(
            parse_auth_challenge(r#"Basic realm="Corporate Intranet", charset="UTF-8""#),
            ("Basic".to_owned(), "Corporate Intranet".to_owned())
        );
        assert_eq!(
            parse_auth_challenge(r#"Digest realm="Area \"51\"", qop="auth""#),
            ("Digest".to_owned(), r#"Area "51""#.to_owned())
        );
        assert_eq!(
            parse_auth_challenge("NTLM"),
            ("NTLM".to_owned(), String::new())
        );
        // Strips bidi override and control characters from hostile realms.
        assert_eq!(
            parse_auth_challenge("Basic realm=\"Admin\u{202E}Spoof\x07\""),
            ("Basic".to_owned(), "AdminSpoof".to_owned())
        );
    }

    #[test]
    fn dialog_text_sanitizer_clamps_and_strips_bidi() {
        let clean = sanitize_dialog_text("Hello\r\nWorld\u{202E}!", true, 50);
        assert_eq!(clean, "Hello\nWorld!");
        let clamped = sanitize_dialog_text("abcdef", false, 4);
        assert_eq!(clamped, "abcd…");
    }
}
