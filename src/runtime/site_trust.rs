#[cfg(windows)]
fn attach_trust_handlers(
    wv: &WebView,
    trust: crate::browser::trust::Shared,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    private: bool,
    tab_id: Option<String>,
) {
    use webview2_com::{
        LaunchingExternalUriSchemeEventHandler, Microsoft::Web::WebView2::Win32::*,
        ServerCertificateErrorDetectedEventHandler,
    };
    use wv2core::{Interface, PWSTR};
    let Ok(core) = (unsafe { wv.controller().CoreWebView2() }) else {
        return;
    };
    if let Ok(core18) = core.cast::<ICoreWebView2_18>() {
        let policy = trust.clone();
        let proxy_proto = proxy.clone();
        let tab_proto = tab_id;
        let handler = LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            if let Ok(true) = crate::browser::trust::sync_from_disk(&policy) {
                let _ = proxy_proto.send_event(AppEvent::ClearCertificateDecisions);
            }
            if let Some(ref tab_id) = tab_proto {
                return handle_external_protocol_for_tab(
                    &args,
                    &policy,
                    &proxy_proto,
                    tab_id,
                    private,
                );
            }
            if policy.lock().unwrap().protocols.is_empty() {
                return Ok(());
            }
            unsafe {
                let mut ptr = PWSTR::null();
                if args.Uri(&mut ptr).is_err() {
                    return args.SetCancel(true);
                }
                let Ok(uri) = url::Url::parse(&take_pwstr(ptr)) else {
                    return args.SetCancel(true);
                };
                let mut origin = PWSTR::null();
                let mut gesture = Default::default();
                let _ = args.IsUserInitiated(&mut gesture);
                let from = if args.InitiatingOrigin(&mut origin).is_ok() {
                    take_pwstr(origin)
                } else {
                    String::new()
                };
                if policy
                    .lock()
                    .unwrap()
                    .protocol_blocked(&from, uri.scheme(), gesture.as_bool())
                {
                    args.SetCancel(true)?;
                }
                // PopupWindow keeps WebView2's native confirmation so OAuth popups stay unobstructed.
            }
            Ok(())
        }));
        let mut token = Default::default();
        if let Err(e) = unsafe { core18.add_LaunchingExternalUriScheme(&handler, &mut token) } {
            tracing::warn!(error=%e,"could not attach external protocol restrictions");
        }
    }
    if private {
        return;
    }
    if let Ok(core14) = core.cast::<ICoreWebView2_14>() {
        let handler = ServerCertificateErrorDetectedEventHandler::create(Box::new(
            move |_, args| {
                use base64::Engine;
                use sha2::{Digest, Sha256};
                let Some(args) = args else { return Ok(()) };
                if trust.lock().unwrap().certificates.is_empty() {
                    return Ok(());
                }
                unsafe {
                    let mut status = Default::default();
                    args.ErrorStatus(&mut status)?;
                    if status != COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID {
                        return Ok(());
                    }
                    let mut ptr = PWSTR::null();
                    args.RequestUri(&mut ptr)?;
                    let Some(origin) = crate::browser::trust::origin(&take_pwstr(ptr)) else {
                        return Ok(());
                    };
                    let cert = args.ServerCertificate()?;
                    let mut pem = PWSTR::null();
                    cert.ToPemEncoding(&mut pem)?;
                    let encoded = take_pwstr(pem)
                        .lines()
                        .filter(|l| !l.starts_with("-----"))
                        .collect::<String>();
                    let Ok(der) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
                        return Ok(());
                    };
                    let key = format!("{origin} {:x}", Sha256::digest(der));
                    if !trust.lock().unwrap().certificates.contains(&key) {
                        return Ok(());
                    }
                    // Verify against SQLite before trusting so an unfocused window cannot
                    // re-poison the shared WebView2 profile cache with a revoked exception.
                    match crate::browser::trust::sync_from_disk(&trust) {
                        Ok(clear_needed) => {
                            if clear_needed {
                                let _ = proxy.send_event(AppEvent::ClearCertificateDecisions);
                            }
                            if trust.lock().unwrap().certificates.contains(&key) {
                                args.SetAction(
                                    COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW,
                                )?;
                            }
                        }
                        Err(()) => {
                            tracing::warn!(
                                "could not verify certificate exception against local trust database"
                            );
                        }
                    }
                }
                Ok(())
            },
        ));
        let mut token = Default::default();
        if let Err(e) = unsafe { core14.add_ServerCertificateErrorDetected(&handler, &mut token) } {
            tracing::warn!(error=%e,"could not attach certificate policy");
        }
    }
}

#[cfg(windows)]
fn clear_all_certificate_decisions(
    chrome: &WebView,
    tabs: &HashMap<String, WebView>,
    panels: &HashMap<String, WebView>,
    popups: &HashMap<u64, PopupWindow>,
    trust: &crate::browser::trust::Shared,
) {
    use webview2_com::{
        ClearServerCertificateErrorActionsCompletedHandler,
        Microsoft::Web::WebView2::Win32::ICoreWebView2_14,
    };
    use wv2core::Interface;
    // Chrome owns a live regular-profile controller even on an empty new tab.
    let views = std::iter::once(chrome)
        .chain(tabs.values())
        .chain(panels.values())
        .chain(popups.values().map(|popup| &popup.content));
    let generation = trust.lock().unwrap().clear_generation;
    let remaining = std::rc::Rc::new(std::cell::Cell::new(views.clone().count()));
    for view in views {
        let trust = trust.clone();
        let remaining = remaining.clone();
        let done =
            ClearServerCertificateErrorActionsCompletedHandler::create(Box::new(move |result| {
                if let Err(err) = result {
                    tracing::warn!(error=%err, "WebView2 could not clear certificate decisions");
                } else {
                    remaining.set(remaining.get() - 1);
                    if remaining.get() == 0 {
                        trust.lock().unwrap().certificates_cleared(generation);
                    }
                }
                Ok(())
            }));
        let result = unsafe {
            view.controller()
                .CoreWebView2()
                .and_then(|core| core.cast::<ICoreWebView2_14>())
                .and_then(|core| core.ClearServerCertificateErrorActions(&done))
        };
        if let Err(err) = result {
            tracing::warn!(error=%err, "Could not request certificate cache clear");
        }
    }
}
