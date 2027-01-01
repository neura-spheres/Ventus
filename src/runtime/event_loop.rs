{
        *control_flow = ControlFlow::Wait;
        let _evt_label = event_label(&event);
        // Placed before all event-loop work (including incognito cleanup / popup closing)
        // so neither watchdog nor MainEventTimer has a blind spot at the top of a turn.
        let _watchdog_guard = main_watchdog.enter(_evt_label);
        let _evt_timer = MainEventTimer {
            start: Instant::now(),
            label: _evt_label,
        };
        #[cfg(windows)]
        let pending_popup_count = PENDING_POPUPS.with(|q| q.borrow().len())
            + INFLIGHT_POPUPS.with(|m| m.borrow().len());
        #[cfg(not(windows))]
        let pending_popup_count = 0usize;
        let in_flight_blur = BLUR_CAPTURE_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight_count(BLUR_CAPTURE_STALE_MS);
        main_watchdog.set_counters(
            content_views.len() + app_panel_views.len() + popups.len(),
            in_flight_blur,
            pending_popup_count,
            normal_ubol.running || incognito_ubol.running,
        );
        // Checked before every event, so no path that changes the workspace can skip it and a new
        // Incognito workspace never starts on the last one's profile.
        #[cfg(windows)]
        {
            let hide = incognito_capture_blocked(&state);
            set_screenshot_protection(window.hwnd() as isize, hide && state.active_is_incognito());
            for popup in popups.values().filter(|p| p.incognito) {
                set_screenshot_protection(popup.window.hwnd() as isize, hide);
            }
        }
        let ai_chat_swapped = state.sync_ai_chat();
        if ai_chat_swapped {
            spotlight_generation.fetch_add(1, Ordering::SeqCst);
            state.push_ai_chat_to_chrome(&chrome);
        }
        let had_incognito = std::mem::replace(&mut incognito_open, state.tab_manager.has_incognito());
        if had_incognito && !incognito_open {
            #[cfg(windows)]
            {
                clear_pending_popups(true);
                clear_inflight_popups(true);
            }
            let ids: Vec<u64> = popups.iter().filter(|(_, p)| p.incognito).map(|(id, _)| *id).collect();
            for id in ids {
                close_popup(&mut popups, id);
            }
            renew_incognito_profile(
                &data_dir,
                &state.settings,
                &mut incognito_data_dir,
                &mut incognito_web_context,
                &mut incognito_ubol,
            );
        }
        if auto_pip_prompt.as_ref().is_some_and(|p| state.minimized
            || state.tab_manager.active_tab_id.as_ref() == Some(&p.tab_id)
            || !content_views.contains_key(&p.tab_id))
        {
            auto_pip_prompt = None;
        }
        let orphan_pips: Vec<u64> = popups
            .iter()
            .filter(|(_, p)| {
                p.opener_tab_id()
                    .is_some_and(|tid| state.tab_manager.get_tab(tid).is_none()
                        && !tid.strip_prefix("__app__:").is_some_and(|url| app_panel_views.contains_key(url)))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in orphan_pips {
            close_popup(&mut popups, id);
        }
        #[cfg(windows)]
        if let Event::UserEvent(e) = &event {
            if legacy::stale(e, &state) {
                if let AppEvent::NativeDialogPrompt { id, .. } = e {
                    cancel_native_dialog_by_id(id);
                }
                return;
            }
        }
        let _ = &elwt;

        if ai_chat_swapped || matches!(&event, Event::UserEvent(AppEvent::Chrome(
            ChromeCommand::AiStop | ChromeCommand::AiMessage { .. } |
            ChromeCommand::AiQuickAction { .. } | ChromeCommand::AiClearChat | ChromeCommand::LoadAiSession { .. }
        ))) {
            agent_paused = false;
            held_agent_request = None;
            agent_approval = None;
            let previous=ai_generation.fetch_add(1, Ordering::SeqCst);
            let reason = match &event {
                _ if ai_chat_swapped => "incognito_switch",
                Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiStop)) => "stop",
                Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiClearChat)) => "clear",
                Event::UserEvent(AppEvent::Chrome(ChromeCommand::LoadAiSession{..})) => "change_session",
                _ => "new_request",
            };
            if previous!=0 {
                tracing::debug!(target:"ventus::ai::agent",run=agent_log::id(previous),reason,
                    pending=state.ai_pending_tools.lock().unwrap().len(),"generation retired");
            }
            state.ai_pending_tools.lock().unwrap().clear();
            if std::mem::take(&mut outside_shown) {
                outside_stopped |= matches!(&event, Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiStop)));
                let _ = chrome.evaluate_script("window.__neura.outsideAgentEnded()");
            }
        }

        let event = match event {
            Event::UserEvent(event) => match event.from_current_run() {
                Some(event) => Event::UserEvent(event),
                None => return,
            },
            event => event,
        };
        match event {
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiPause { paused })) => {
                tracing::info!(target:"ventus::ai::agent",run=agent_log::id(ai_generation.load(Ordering::SeqCst)),
                    paused,awaiting_approval=agent_approval.is_some(),"pause changed");
                agent_paused = paused;
                if !paused {
                    if let Some(request) = held_agent_request.take() {
                        let _ = proxy_main.send_event(AppEvent::AgentRequest(request));
                    }
                }
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiDecision { id, allow, all })) => {
                if agent_approval.as_ref() == Some(&id) && (!allow || !agent_paused) {
                    agent_approval = None;
                    outside_stopped &= !(allow && outside_shown);
                    // Only an outside app can be given a whole session.
                    let step = state.settings.ai.outside.ask == crate::config::OutsideAsk::Step;
                    let answer = if allow && all && outside_shown && !step { agent_json!("all") } else { agent_json!(allow) };
                    agent_reply(&state.ai_pending_tools, &id, answer);
                } else {
                    tracing::debug!(target:"ventus::ai::agent",run=agent_log::id(ai_generation.load(Ordering::SeqCst)),
                        agent_paused,allow,"stale or paused decision ignored");
                }
            }
            Event::UserEvent(AppEvent::OutsideAgentEnded { generation, last }) => {
                // A newer run already cleaned up and may be showing its own prompt.
                if generation == ai_generation.load(Ordering::SeqCst) && !agent_log::busy(generation) {
                    agent_paused &= !last;
                    held_agent_request = None;
                    if let Some(id) = agent_approval.take() {
                        state.ai_pending_tools.lock().unwrap().remove(&id);
                    }
                    if outside_shown {
                        outside_shown = !last;
                        let _ = chrome.evaluate_script(&format!("window.__neura.outsideAgentEnded({last})"));
                    }
                }
            }
            #[cfg(windows)]
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::OutsideControl { action, app })) => {
                let show = |message: String| {
                    let _ = chrome.evaluate_script(&format!("window.__neura&&window.__neura.{message}"));
                };
                if action.starts_with("copy_") {
                    show(match outside.copy_text(&action) {
                        Ok(text) if write_clipboard_text(&text, clipboard_owner).is_ok() => "showSuccess('Copied')".into(),
                        Ok(_) => "showError('Could not copy to the clipboard')".into(),
                        Err(error) => format!("showError({})", agent_json!(error.to_string())),
                    });
                    return;
                }
                match outside.change(&action, &app) {
                    Ok(message) if message.is_empty() => {}
                    Ok(message) => show(format!("showSuccess({})", agent_json!(message))),
                    Err(error) => show(format!("showError({})", agent_json!(error.to_string()))),
                }
                match control::apps() {
                    Ok(apps) => show(format!("setAiApps({apps})")),
                    Err(error) => {
                        tracing::warn!(target: "ventus::control", %error, "could not list AI apps");
                        show(format!("showError({})", agent_json!(error.to_string())));
                    }
                }
            }
            Event::UserEvent(AppEvent::ChromeLoadStarted) => {
                chrome_ready_done = false;
            }

            Event::UserEvent(AppEvent::ChromeReady) => {
                if chrome_ready_done {
                    return;
                }
                chrome_ready_done = true;
                reset_chrome_layout_caches();
                let js = state.chrome_state_json();
                let _ = chrome
                    .evaluate_script(&format!("window.__neura&&window.__neura.setState({})", js));
                if new_window {
                    let _ = chrome.evaluate_script("document.documentElement.classList.add('extra-window')");
                }
                sync_window_maximized(&chrome, custom_maximized || window.is_maximized());
                apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
                state.push_newtab_wallpaper_to_chrome(&chrome);
                state.push_quick_link_favicons_to_chrome(&chrome);
                if state.content_cover_open {
                    let _ = chrome.evaluate_script(
                        "window.__neura&&window.__neura.showContentLoading&&window.__neura.showContentLoading()",
                    );
                }
                if !onboarding_done {
                    let _ = chrome.evaluate_script(
                        "setTimeout(()=>window.__neura&&window.__neura.showOnboarding(),100)",
                    );
                }
                if !chrome_shown {
                    chrome_shown = true;
                    keep_frameless(&window);
                    window.set_visible(true);
                }
                if state.settings.privacy.ad_blocker_enabled && normal_ubol.generation == 0 {
                    if let Some(dir) = ubol_dir.as_deref() {
                        start_ubol_sync(&mut normal_ubol, false, ubol_sites(&state, false), &chrome, None, dir, &proxy_main, &rt);
                    }
                }
                // The startup update check may have finished before the UI existed (its
                // setUpdateState call no-op'd against a missing window.__neura). Flush any
                // pending result now so the bottom-right notification still appears.
                if let (Some(version), Some(notes)) = (
                    state.pending_update_version.clone(),
                    state.pending_update_notes.clone(),
                ) {
                    let v = serde_json::to_string(&version).unwrap_or_default();
                    let n = serde_json::to_string(&notes).unwrap_or_default();
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura && window.__neura.setUpdateState({{status:'available',version:{},notes:{}}})",
                        v, n
                    ));
                }
                refresh_trends(&mut state, &proxy_main, &rt);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::CheckForUpdate)) => {
                tracing::info!(target: "ventus::feature", action = "check_update", "feature action");
                // A download in the background (or one waiting to install) is the answer:
                // reopen its progress instead of checking GitHub again.
                if app::push_update_progress(&state, &chrome) {
                    return;
                }
                let proxy_upd = proxy_main.clone();
                let beta = state.settings.beta_channel;
                rt.spawn(async move {
                    match updater::check_latest(beta).await {
                        Ok(Some(info)) => {
                            let _ = proxy_upd.send_event(AppEvent::UpdateCheckResult {
                                available: true,
                                version: info.version,
                                notes: info.notes,
                                download_url: info.download_url,
                            });
                        }
                        Ok(None) => {
                            let _ = proxy_upd.send_event(AppEvent::UpdateCheckResult {
                                available: false,
                                version: String::new(),
                                notes: String::new(),
                                download_url: String::new(),
                            });
                        }
                        Err(e) => {
                            let _ = proxy_upd.send_event(AppEvent::UpdateCheckFailed {
                                message: e.to_string(),
                            });
                        }
                    }
                });
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::LoadNeuraFeed)) => {
                tracing::info!(target: "ventus::feature", action = "load_neura_feed", "feature action");
                let proxy_feed = proxy_main.clone();
                rt.spawn(async move {
                    let res = match shared_http_client() {
                        Some(client) => {
                            client
                                .get("https://feed.neuraspheres.com/api/recent-news?limit=15")
                                .timeout(std::time::Duration::from_secs(10))
                                .send()
                                .await
                                .map_err(|e| e.to_string())
                        }
                        None => Err("http client unavailable".to_string()),
                    };
                    match res {
                        Ok(resp) => match resp.json::<serde_json::Value>().await {
                            Ok(json) => {
                                let articles = slim_feed_articles(&json);
                                let _ =
                                    proxy_feed.send_event(AppEvent::NeuraFeedLoaded { articles });
                            }
                            Err(e) => {
                                let _ = proxy_feed.send_event(AppEvent::NeuraFeedFailed {
                                    message: e.to_string(),
                                });
                            }
                        },
                        Err(e) => {
                            let _ = proxy_feed.send_event(AppEvent::NeuraFeedFailed {
                                message: e.to_string(),
                            });
                        }
                    }
                });
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::RefreshTrends)) => {
                tracing::info!(target: "ventus::feature", action = "refresh_trends", "feature action");
                refresh_trends(&mut state, &proxy_main, &rt);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::FetchCurrencyRates)) => {
                tracing::info!(target: "ventus::feature", action = "fetch_currency_rates", "feature action");
                let proxy_cur = proxy_main.clone();
                rt.spawn(async move {
                    let res = match shared_http_client() {
                        Some(c) => c
                            .get("https://open.er-api.com/v6/latest/USD")
                            .timeout(std::time::Duration::from_secs(10))
                            .send()
                            .await
                            .ok(),
                        None => None,
                    };
                    match res {
                        Some(resp) => match resp.json::<serde_json::Value>().await {
                            Ok(json) => {
                                if let Some(rates) = json.get("rates").cloned() {
                                    let _ = proxy_cur
                                        .send_event(AppEvent::CurrencyRatesLoaded { rates });
                                } else {
                                    let _ = proxy_cur.send_event(AppEvent::CurrencyRatesFailed);
                                }
                            }
                            Err(_) => {
                                let _ = proxy_cur.send_event(AppEvent::CurrencyRatesFailed);
                            }
                        },
                        None => {
                            let _ = proxy_cur.send_event(AppEvent::CurrencyRatesFailed);
                        }
                    }
                });
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::GetOllamaModels)) => {
                let proxy = proxy_main.clone();
                rt.spawn(async move {
                    let models = ai::ollama::installed_models().await.unwrap_or_default();
                    let _ = proxy.send_event(AppEvent::OllamaModels(models));
                });
            }
            Event::UserEvent(AppEvent::OllamaModels(models)) => {
                if let Ok(result) = serde_json::to_string(&models) {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura&&window.__neura.setOllamaModels({result})"
                    ));
                }
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::BookmarkImportSources)) => {
                let proxy = proxy_main.clone();
                rt.spawn_blocking(move || {
                    let sources = browser::bookmark_import::sources();
                    let _ = proxy.send_event(AppEvent::BookmarkSources(sources));
                });
            }
            Event::UserEvent(AppEvent::BookmarkSources(sources)) => {
                if let Ok(list) = serde_json::to_string(&sources) {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura&&window.__neura.setBookmarkSources({list})"
                    ));
                }
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::GetHistoryPage {
                query,
                offset,
                reply,
                choices,
            })) => {
                let proxy = proxy_main.clone();
                rt.spawn_blocking(move || {
                    let path = utils::platform::data_dir().join("neura.db");
                    let read = database::open(&path).and_then(|conn| {
                        migrations::add_functions(&conn)?;
                        app::history_page(&conn, &query, offset, &reply, choices)
                    });
                    // The page waits for an answer, so it always gets one.
                    let page = read.unwrap_or_else(|error| {
                        tracing::warn!(target: "ventus::history", %error, "history not read");
                        serde_json::json!({"reply": reply, "offset": offset, "items": [], "error": true})
                    });
                    let _ = proxy.send_event(AppEvent::HistoryPage(page.to_string()));
                });
            }
            Event::UserEvent(AppEvent::HistoryPage(page)) => {
                let _ = chrome.evaluate_script(&format!(
                    "window.__neura&&window.__neura.setHistoryPage({page})"
                ));
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::BookmarkImport { path, name })) => {
                use browser::bookmark_import;
                let proxy = proxy_main.clone();
                let picker = rfd::FileDialog::new()
                    .set_parent(&window)
                    .set_title("Import bookmarks")
                    .add_filter("Bookmarks file", &["html", "htm"]);
                rt.spawn_blocking(move || {
                    let found = path
                        .or_else(|| picker.pick_file())
                        .map(|path| bookmark_import::read(&path))
                        .transpose()
                        .map_err(|error| {
                            tracing::warn!(error = format!("{error:#}"), "bookmarks not read");
                            error.to_string()
                        });
                    let _ = proxy.send_event(AppEvent::BookmarksRead { name, found });
                });
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::BookmarkExport)) => {
                // Another window may have added some.
                state.reload_bookmarks();
                let count = state.cached_bookmarks.len();
                let html = browser::bookmark_import::to_html(
                    &state.bookmark_bar_order,
                    &state.cached_bookmark_folders,
                    &state.cached_bookmarks,
                );
                let day = chrono::Local::now().format("%Y-%m-%d");
                let picker = rfd::FileDialog::new()
                    .set_parent(&window)
                    .set_title("Export bookmarks")
                    .set_file_name(format!("ventus-bookmarks-{day}.html"))
                    .add_filter("Bookmarks file", &["html"]);
                let proxy = proxy_main.clone();
                rt.spawn_blocking(move || {
                    let Some(path) = picker.save_file() else {
                        return;
                    };
                    let saved = std::fs::write(path, html).map_err(|error| {
                        tracing::warn!(%error, "bookmarks not exported");
                        "The file couldn't be saved there. Choose another folder.".to_string()
                    });
                    let plural = if count == 1 { "" } else { "s" };
                    let saved = saved.map(|()| format!("Exported {count} bookmark{plural}."));
                    let _ = proxy.send_event(AppEvent::BookmarksExported(saved));
                });
            }
            Event::UserEvent(AppEvent::BookmarksExported(saved)) => {
                let kind = if saved.is_ok() { "success" } else { "error" };
                let message = serde_json::Value::String(saved.unwrap_or_else(|error| error));
                let _ = chrome.evaluate_script(&format!(
                    "window.__neura&&window.__neura.mediaNotice({message},'{kind}')"
                ));
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::ChatGptAccount { action, profile })) => {
                if action == ai::chatgpt::AccountAction::Cancel {
                    if let Some(task) = chatgpt_account_task.take() {
                        task.abort();
                    }
                }
                if chatgpt_account_task.is_none() {
                    chatgpt_account_request = chatgpt_account_request.wrapping_add(1);
                    let request = chatgpt_account_request;
                    let proxy = proxy_main.clone();
                    chatgpt_account_task = Some(rt.spawn(async move {
                        let state = ai::chatgpt::account_action(action, profile.as_deref()).await;
                        let _ = proxy.send_event(AppEvent::ChatGptAccountState(request, state));
                    }));
                }
            }
            Event::UserEvent(AppEvent::ChatGptAccountState(request, state)) => {
                if request != chatgpt_account_request {
                    return;
                }
                chatgpt_account_task = None;
                if let Ok(result) = serde_json::to_string(&state) {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura&&window.__neura.setChatGptAccount({result})"
                    ));
                }
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiMessage { text, browse })) => {
                let attachments = std::mem::take(&mut state.pending_ai_attachments);
                if let Err(attachments) = handle_ai_message(
                    text,
                    browse,
                    attachments,
                    &state,
                    &chrome,
                    &proxy_main,
                    &rt,
                    &ai_generation,
                ) {
                    state.pending_ai_attachments = attachments;
                }
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::SpotlightAiQuery { text, history })) => {
                handle_spotlight_ai_query(text, history, &state, &proxy_main, &rt, &spotlight_generation);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiQuickAction { action })) => {
                handle_ai_quick_action(action, &state, &chrome, &proxy_main, &rt, &ai_generation);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AiStop)) => {
                tracing::info!(target: "ventus::ai", "ai stop requested");
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AuthSignUp { email, password })) => {
                tracing::info!(target: "ventus::auth", mode = "sign_up", email_domain = %email_domain(&email), "auth requested");
                auth_email_password(true, email, password, &state, &proxy_main, &rt);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AuthSignIn { email, password })) => {
                tracing::info!(target: "ventus::auth", mode = "sign_in", email_domain = %email_domain(&email), "auth requested");
                auth_email_password(false, email, password, &state, &proxy_main, &rt);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AuthSignInGoogle)) => {
                tracing::info!(target: "ventus::auth", mode = "google", "auth requested");
                if let Some(port) = auth_google(&state, &chrome, &proxy_main, &rt) {
                    #[cfg(windows)]
                    {
                        auth_window = None;
                        if let Some(ctx) = content_web_context.as_mut() {
                            auth_window = spawn_auth_window(
                                elwt,
                                &window,
                                port,
                                ctx,
                                proxy_main.clone(),
                                &browser_args,
                            );
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AccountUpdateProfile {
                username,
                full_name,
                birthdate,
                bio,
            })) => {
                tracing::info!(target: "ventus::auth", action = "profile_update", "account action");
                account_update_profile(
                    username,
                    full_name,
                    birthdate,
                    bio,
                    &state,
                    &proxy_main,
                    &rt,
                );
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AccountSetPhoto { data_uri })) => {
                tracing::info!(target: "ventus::auth", action = "photo_update", bytes = data_uri.len(), "account action");
                account_set_photo(data_uri, &state, &chrome, &proxy_main, &rt);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::AccountChangePassword {
                current,
                new_password,
            })) => {
                tracing::info!(target: "ventus::auth", action = "password_change", "account action");
                account_change_password(current, new_password, &state, &proxy_main, &rt);
            }

            // JS resize-handle mousedown → initiate native Win32 resize via ReleaseCapture
            // + SendMessage(WM_NCLBUTTONDOWN, hit_code).  This is the standard way to
            // trigger a system resize loop from a frameless window without NC hit testing.
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::BeginResize { edge })) => {
                #[cfg(windows)]
                if !state.content_fullscreen && window.fullscreen().is_none() {
                    begin_window_resize(window.hwnd() as isize, &edge);
                }
            }

            Event::UserEvent(AppEvent::CopyImageResult { success }) => {
                let js = if success {
                    "window.__neura && window.__neura.showSuccess('Image copied to clipboard')"
                } else {
                    "window.__neura && window.__neura.showError('Could not copy image')"
                };
                let _ = chrome.evaluate_script(js);
            }

            Event::UserEvent(AppEvent::PwdFillRequest {
                ref tab_id,
                ref origin,
                field,
            }) => {
                // Offer the saved accounts in the browser UI. Nothing reaches the page until
                // the user picks one, so hidden forms cannot collect passwords on load.
                let creds = crate::storage::passwords::for_origin(
                    &state.conn,
                    &state.pwd_key,
                    origin,
                )
                .unwrap_or_default();
                if !creds.is_empty()
                    && state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str())
                {
                    let accounts: Vec<_> = creds
                        .iter()
                        .map(|c| serde_json::json!({"id": c.id, "username": c.username}))
                        .collect();
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura && window.__neura.showFillPassword({},{},{},{})",
                        serde_json::to_string(tab_id).unwrap_or_default(),
                        serde_json::to_string(origin).unwrap_or_default(),
                        serde_json::Value::from(accounts),
                        serde_json::to_string(&field).unwrap_or_default()
                    ));
                } else if state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str()) {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura && window.__neura.hidePasswordOffer({})",
                        serde_json::to_string(tab_id).unwrap_or_default()
                    ));
                }
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::PwdFill { ref tab_id, ref id })) => {
                let cred = crate::storage::passwords::get(&state.conn, &state.pwd_key, id)
                    .ok()
                    .flatten();
                // Re-check the tab's real origin: it may have navigated since the offer.
                if let (Some(c), Some(wv)) = (cred, content_views.get(tab_id)) {
                    let here = wv
                        .url()
                        .ok()
                        .and_then(|url| crate::storage::passwords::page_origin(&url));
                    if here.as_deref() == Some(c.origin.as_str()) {
                        eval_page(wv, &format!(
                            "window.__ventusPwd && window.__ventusPwd.fill({},{})",
                            serde_json::to_string(&c.username).unwrap_or_default(),
                            serde_json::to_string(&c.password).unwrap_or_default()
                        ));
                        let _ = crate::storage::passwords::touch(&state.conn, &c.origin, &c.username);
                    }
                }
            }

            Event::UserEvent(AppEvent::PwdOfferHide { ref tab_id }) => {
                let _ = chrome.evaluate_script(&format!(
                    "window.__neura && window.__neura.hidePasswordOffer({})",
                    serde_json::to_string(tab_id).unwrap_or_default()
                ));
            }

            Event::UserEvent(AppEvent::PwdSignupForm { ref tab_id, ref origin, field }) => {
                if state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str()) {
                    let password = crate::storage::passwords::generate();
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura && window.__neura.showGeneratedPassword({},{},{},{})",
                        serde_json::to_string(tab_id).unwrap_or_default(),
                        serde_json::to_string(origin).unwrap_or_default(),
                        serde_json::to_string(&password).unwrap_or_default(),
                        serde_json::to_string(&field).unwrap_or_default()
                    ));
                    state.pwd_generated = Some((tab_id.clone(), origin.clone(), password));
                }
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::PwdUseGenerated { ref tab_id })) => {
                let offer = state
                    .pwd_generated
                    .take()
                    .filter(|(offer_tab, _, _)| offer_tab == tab_id);
                if let (Some((_, origin, password)), Some(wv)) = (offer, content_views.get(tab_id)) {
                    let here = wv
                        .url()
                        .ok()
                        .and_then(|url| crate::storage::passwords::page_origin(&url));
                    // Same check as filling a saved login: only the site it was offered to.
                    if here.as_deref() == Some(origin.as_str()) {
                        eval_page(wv, &format!(
                            "window.__ventusPwd && window.__ventusPwd.fillNew({})",
                            serde_json::to_string(&password).unwrap_or_default()
                        ));
                    }
                }
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::ClearSiteData)) => {
                // The origin comes from the tab's real URL, never from the page or chrome UI.
                let view = state
                    .tab_manager
                    .active_tab_id
                    .as_ref()
                    .and_then(|id| content_views.get(id));
                let origin = view
                    .and_then(|wv| wv.url().ok())
                    .and_then(|url| crate::storage::passwords::page_origin(&url));
                let message = match (view, origin) {
                    (Some(wv), Some(origin)) if clear_site_data(wv, &origin) => {
                        format!("showSuccess({})", serde_json::to_string(&format!(
                            "Cleared saved data for {}. You're still signed in.",
                            origin.trim_start_matches("https://")
                        )).unwrap_or_default())
                    }
                    _ => "showError('This page has no site data to clear.')".to_string(),
                };
                let _ = chrome.evaluate_script(&format!("window.__neura && window.__neura.{message}"));
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::PwdReveal { ref id })) => {
                if state.pwd_unlocked() {
                    app::reveal_password(&state, &chrome, id);
                } else {
                    let id = id.clone();
                    let proxy = proxy_main.clone();
                    #[cfg(windows)]
                    let hwnd = window.hwnd() as isize;
                    #[cfg(not(windows))]
                    let hwnd = 0isize;
                    std::thread::spawn(move || {
                        let error = verify_user(hwnd, "Ventus wants to show a saved password.").err();
                        let _ = proxy.send_event(AppEvent::PwdRevealVerified { id, error });
                    });
                }
            }

            // Whoever is at this computer could otherwise send its passwords to their own account.
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::PasswordSync {
                action,
                passphrase,
            })) => {
                let shares = !matches!(action.as_str(), "pause" | "remove");
                let ask = shares && !state.pwd_unlocked();
                let proxy = proxy_main.clone();
                #[cfg(windows)]
                let hwnd = window.hwnd() as isize;
                #[cfg(not(windows))]
                let hwnd = 0isize;
                std::thread::spawn(move || {
                    let message = "Ventus wants to sync your saved passwords.";
                    let error = ask.then(|| verify_user(hwnd, message).err()).flatten();
                    let _ = proxy.send_event(AppEvent::PasswordSyncVerified { action, passphrase, error });
                });
            }

            Event::UserEvent(AppEvent::PwdCapture {
                ref tab_id,
                ref origin,
                ref username,
                ref password,
            }) => {
                if !username.is_empty() && !password.is_empty() {
                    let stored = crate::storage::passwords::stored_password(
                        &state.conn,
                        &state.pwd_key,
                        origin,
                        username,
                    )
                    .unwrap_or(None);
                    if stored.as_deref() != Some(password.as_str()) {
                        let is_update = stored.is_some();
                        state.pending_pwd_save = Some((
                            tab_id.clone(),
                            origin.clone(),
                            username.clone(),
                            password.clone(),
                        ));
                        let _ = chrome.evaluate_script(&format!(
                            "window.__neura && window.__neura.showSavePassword({},{},{},{})",
                            serde_json::to_string(origin).unwrap_or_default(),
                            serde_json::to_string(username).unwrap_or_default(),
                            is_update,
                            serde_json::to_string(tab_id).unwrap_or_default()
                        ));
                    }
                }
            }

            // Image bytes (or failure) returned by the content WebView for a "Save image as".
            Event::UserEvent(AppEvent::SaveImageData { id, ok, data }) => {
                if let Some(pending) = pending_image_saves.remove(&id) {
                    let PendingImageSave { dest, url, referer } = pending;
                    let dest_str = dest.to_string_lossy().to_string();
                    let proxy_sa = proxy_main.clone();
                    if ok && data.starts_with("data:") {
                        // The page successfully read the image — decode and write it.
                        rt.spawn(async move {
                            let success = decode_data_url(&data)
                                .and_then(|bytes| Ok(std::fs::write(&dest, bytes)?))
                                .is_ok();
                            let _ = proxy_sa.send_event(AppEvent::DownloadCompleted {
                                url,
                                path: Some(dest_str),
                                success,
                            });
                        });
                    } else if url.starts_with("http") {
                        // The page couldn't read it (cross-origin, no CORS) — fetch server-side,
                        // where CORS doesn't apply, using the page URL as Referer.
                        rt.spawn(async move {
                            let success = match fetch_image_bytes(&url, &referer).await {
                                Ok(bytes) => std::fs::write(&dest, bytes).is_ok(),
                                Err(_) => false,
                            };
                            let _ = proxy_sa.send_event(AppEvent::DownloadCompleted {
                                url,
                                path: Some(dest_str),
                                success,
                            });
                        });
                    } else {
                        // blob:/other scheme the page failed on — nothing more we can do.
                        let _ = proxy_sa.send_event(AppEvent::DownloadCompleted {
                            url,
                            path: Some(dest_str),
                            success: false,
                        });
                    }
                }
            }

            Event::UserEvent(AppEvent::CopyImageData { tab_id, ok, data, src }) => {
                if copy_image_pending.as_ref() != Some(&(tab_id.clone(), src.clone())) {
                    return;
                }
                copy_image_pending = None;
                let proxy_cp = proxy_main.clone();
                if ok && data.starts_with("data:") {
                    rt.spawn(async move {
                        let success = decode_data_url(&data)
                            .and_then(|b| write_image_to_clipboard(&b, clipboard_owner))
                            .is_ok();
                        let _ = proxy_cp.send_event(AppEvent::CopyImageResult { success });
                    });
                } else if src.starts_with("http") {
                    let referer = state
                        .tab_manager
                        .get_tab(&tab_id)
                        .map(|t| t.url.clone())
                        .unwrap_or_default();
                    rt.spawn(async move {
                        let success = match fetch_image_bytes(&src, &referer).await {
                            Ok(b) => write_image_to_clipboard(&b, clipboard_owner).is_ok(),
                            Err(_) => false,
                        };
                        let _ = proxy_cp.send_event(AppEvent::CopyImageResult { success });
                    });
                } else {
                    let _ = proxy_cp.send_event(AppEvent::CopyImageResult { success: false });
                }
            }

            Event::UserEvent(AppEvent::DevtoolsCommand { tab_id, generation, message }) => {
                #[cfg(windows)]
                native_inspector::command(&tab_id, &generation, &message, &proxy_main);
            }
            Event::UserEvent(AppEvent::DevtoolsEvent { tab_id, generation, message }) => {
                #[cfg(windows)]
                native_inspector::receive(&tab_id, &generation, &message);
            }
            Event::UserEvent(AppEvent::DevtoolsReady { tab_id, generation }) => {
                #[cfg(windows)]
                native_inspector::ready(&tab_id, &generation, &proxy_main);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::CloseDevtools)) => {
                if let Some(tab_id) = state.tab_manager.active_tab_id.clone() {
                    #[cfg(windows)]
                    native_inspector::close(&tab_id);
                    state.devtools_tabs.remove(&tab_id);
                }
                apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::ResizeDevtools { height })) => {
                if height.is_finite() {
                    state.devtools_height = height.clamp(160.0, 1600.0).round() as u32;
                    apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
                }
            }

            // The actual DevTools frontend is a child WebView connected through native CDP.
            Event::UserEvent(AppEvent::Chrome(command @ (ChromeCommand::OpenDevtools | ChromeCommand::InspectPicker | ChromeCommand::InspectElement { .. }))) => {
                let tab_id = state.tab_manager.active_tab_id.clone().unwrap_or_default();
                if let ChromeCommand::InspectElement { tab_id: requested } = &command {
                    if requested != &tab_id { return; }
                }
                if matches!(command, ChromeCommand::OpenDevtools) && state.devtools_tabs.remove(&tab_id) {
                    #[cfg(windows)]
                    native_inspector::close(&tab_id);
                    apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
                    return;
                }
                let internal = state.tab_manager.active_tab().map(|tab| tab.is_neura_page()).unwrap_or(true);
                let target = if internal { Some(&chrome) } else { content_views.get(&tab_id) };
                #[cfg(windows)]
                if let Some(wv) = target {
                    match native_inspector::open(wv, &window, &tab_id, content_web_context.as_mut().unwrap(), &proxy_main,
                        matches!(command, ChromeCommand::InspectElement { .. }), matches!(command, ChromeCommand::InspectPicker)) {
                        Ok(()) => { state.devtools_tabs.insert(tab_id); }
                        Err(error) => {
                            tracing::warn!(target: "ventus::devtools", %error, "could not create DevTools component");
                            let _ = chrome.evaluate_script("window.__neura&&window.__neura.showError('Developer tools could not be opened')");
                        }
                    }
                }
                apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::WindowDragStart)) => {
                tracing::info!(target: "ventus::window", action = "drag", "window action");
                let _wd_pause = pause_watchdog();
                let _ = window.drag_window();
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::WindowMinimize)) => {
                tracing::info!(target: "ventus::window", action = "minimize", "window action");
                window.set_minimized(true);
                if state.settings.performance.memory_saver_enabled {
                    trim_working_set();
                }
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::WindowMaximize)) => {
                if state.content_fullscreen {
                    return;
                }
                tracing::info!(
                    target: "ventus::window",
                    action = if window.is_maximized() { "restore" } else { "maximize" },
                    "window action"
                );
                custom_maximized = window.is_maximized();
                toggle_window_maximized(&window, &mut custom_maximized);
                sync_window_maximized(&chrome, custom_maximized);
                apply_layout(
                    &chrome,
                    chrome_hwnd,
                    &content_views,
                    &state,
                    &layout_config,
                    &window,
                );
            }

            Event::UserEvent(
                AppEvent::Chrome(ChromeCommand::NewtabPainted { id })
                | AppEvent::NewtabHoldTimeout { id },
            ) => {
                if let Some(tab_id) = state.release_held_content(id) {
                    let still_active_content = state
                        .tab_manager
                        .active_tab()
                        .is_some_and(|tab| tab.id == tab_id && !tab.is_neura_page());
                    if !still_active_content {
                        if let Some(wv) = content_views.get(&tab_id) {
                            set_content_visible_cached(wv, false);
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::BeforeUnloadProbed {
                window: is_window,
                gen,
                tab_id,
                prompt,
            }) => {
                close_gate.on_probed(
                    is_window,
                    gen,
                    tab_id,
                    prompt,
                    &state,
                    &window,
                    &chrome,
                    &proxy_main,
                );
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::WindowClose)) => {
                if close_gate.window_close_must_wait(
                    &state,
                    &content_views,
                    &suspended_tabs,
                    &window,
                    &chrome,
                    &rt,
                    &proxy_main,
                ) {
                    return;
                }
                tracing::info!(target: "ventus::window", action = "close", "window action");
                let _ = window.set_visible(false);
                #[cfg(windows)]
                destroy_popup_shadow();
                if !new_window {
                    save_window_size(&window, &mut state, custom_maximized);
                    save_session(&state);
                }
                push_cloud_sync(&state, &mut sync_dirty, sync_engine.as_ref(), !new_window);
                save_open_cookies(&content_views, &state, &data_dir);
                #[cfg(windows)]
                {
                    let _ = auth_window.take();
                    clear_pending_popups(false);
                    clear_inflight_popups(false);
                }
                popups.clear();
                close_chrome_controller(&chrome);
                normal_ubol.close_pages();
                incognito_ubol.close_pages();
                #[cfg(windows)]
                legacy_hosts.clear();
                main_watchdog.shutdown();
                shutdown_webview2(
                    crash_sentinel.as_deref(),
                    &[webview_data_dir.as_path(), incognito_data_dir.as_path()],
                    &mut content_views,
                    &mut content_hwnds,
                    &mut app_panel_views,
                    &mut content_web_context,
                    &mut incognito_web_context,
                );
                wipe_incognito(&data_dir, &state);
                clear_media_controls(&mut media_controls);
                finish_cloud_sync(&rt, sync_engine.take().map(cloud::engine::Engine::finish));
                exit_now();
            }

            #[cfg(windows)]
            Event::UserEvent(AppEvent::AutoPipReady { generation, tab_id, origin }) => {
                if generation != auto_pip_generation || state.minimized
                    || state.tab_manager.active_tab_id.as_ref() == Some(&tab_id)
                    || popups.values().any(PopupWindow::is_pip)
                {
                    return;
                }
                let Some(wv) = content_views.get(&tab_id) else { return };
                if wv.url().ok().and_then(|url| normalize_webview_origin(&url)).as_ref() != Some(&origin) {
                    return;
                }
                let private = state.tab_manager.tab_is_incognito(&tab_id);
                match current_permission_action(&origin, "auto_pip").as_str() {
                    "block" => {}
                    "allow" if !private => enter_approved_pip(wv, &origin),
                    _ => {
                        let ctx = if private { &mut incognito_web_context } else { &mut content_web_context };
                        let Some(ctx) = ctx.as_mut() else { return };
                        let id = next_popup_id;
                        next_popup_id = next_popup_id.wrapping_add(1).max(1);
                        auto_pip_prompt = show_auto_pip_prompt(
                            elwt, &window, ctx, proxy_main.clone(), webview_theme(&state.settings.appearance.theme),
                            id, tab_id, origin, private,
                        );
                        if let Some(p) = auto_pip_prompt.as_ref().filter(|_| private) {
                            set_screenshot_protection(p.window.hwnd() as isize, incognito_capture_blocked(&state));
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::CreatePopupWindow) => {
                #[cfg(windows)]
                {
                    let (pending, has_more) = PENDING_POPUPS.with(|q| {
                        let mut q = q.borrow_mut();
                        (q.pop_front(), !q.is_empty())
                    });
                    if has_more {
                        let _ = proxy_main.send_event(AppEvent::CreatePopupWindow);
                    }
                    if let Some(pending) = pending {
                        if pending.incognito && !state.tab_manager.has_incognito() {
                            let _ = unsafe { pending.deferral.Complete() };
                        } else {
                            let id = next_popup_id;
                            next_popup_id = next_popup_id.wrapping_add(1).max(1);
                            let web_ctx = if pending.incognito {
                                incognito_web_context.as_mut().unwrap()
                            } else {
                                content_web_context.as_mut().unwrap()
                            };
                            if start_spawn_popup_window(
                                elwt,
                                &window,
                                pending,
                                state.tab_manager.active_tab_id.as_deref(),
                                id,
                                proxy_main.clone(),
                                web_ctx,
                                &browser_args,
                                webview_theme(&state.settings.appearance.theme),
                                state.trust.clone(),
                            ) {
                                let proxy_timeout = proxy_main.clone();
                                rt.spawn(async move {
                                    tokio::time::sleep(POPUP_BUILD_TIMEOUT).await;
                                    let _ = proxy_timeout.send_event(AppEvent::PopupBuildTimeout { id });
                                });
                            }
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::PopupWebViewReady { id }) => {
                #[cfg(windows)]
                {
                    let opener_alive = |tid: &str| {
                        state.tab_manager.get_tab(tid).is_some()
                            || tid
                                .strip_prefix("__app__:")
                                .is_some_and(|url| app_panel_views.contains_key(url))
                    };
                    if let Some(p) = finalize_popup_window(
                        id,
                        state.tab_manager.active_tab_id.as_deref(),
                        state.tab_manager.has_incognito(),
                        opener_alive,
                        proxy_main.clone(),
                    ) {
                        if p.is_pip() {
                            auto_pip_prompt = None;
                            for (&old_id, existing) in popups.iter_mut().filter(|(_, p)| p.is_pip()) {
                                existing.request_pip_close(old_id, &proxy_main, &rt, false);
                            }
                            if let Some(opener) = p.opener_tab_id() {
                                set_pip_owner(opener, Some(id), true);
                            }
                        }
                        if p.incognito {
                            set_screenshot_protection(
                                p.window.hwnd() as isize,
                                incognito_capture_blocked(&state),
                            );
                        }
                        layout_popup(&p);
                        if p.is_auto_entered() {
                            show_window_no_activate(&p.window);
                        } else {
                            p.window.set_visible(true);
                        }
                        popups.insert(id, p);
                    }
                }
            }

            Event::UserEvent(AppEvent::PopupBuildTimeout { id }) => {
                #[cfg(windows)]
                timeout_inflight_popup(id);
            }

            Event::UserEvent(AppEvent::CreateTabFromHandoff) => {
                #[cfg(windows)]
                {
                    let pendings: Vec<PendingTabHandoff> =
                        PENDING_TAB_HANDOFFS.with(|q| q.borrow_mut().drain(..).collect());
                    for pending in pendings {
                        // WebMessageReceived and NewWindowRequested can arrive in either order.
                        // Only the native request supplies a destination and authorizes a new tab.
                        let disposition = pending.hint.take()
                            .and_then(|hint| hint.disposition(&pending.url, pending.user_initiated))
                            .filter(|_| pending.opener.as_ref().is_some_and(|id|
                                state.tab_manager.active_tab_id.as_ref() == Some(id)
                                    && state.tab_manager.tab_is_incognito(id) == pending.incognito));
                        let tab = match disposition {
                            Some(foreground) => state.tab_manager.open_link(&pending.url, foreground),
                            None => state.tab_manager.new_tab_in_profile(&pending.url, pending.incognito),
                        };
                        let Some(tab_id) = tab.map(|tab| tab.id.clone())
                        else {
                            let _ = unsafe { pending.deferral.Complete() };
                            continue;
                        };
                        let is_incog = pending.incognito;
                        let ctx = if is_incog {
                            incognito_web_context.as_mut().unwrap()
                        } else {
                            content_web_context.as_mut().unwrap()
                        };
                        let built = build_content_webview(
                            &window,
                            &tab_id,
                            &pending.url,
                            AppLayout::calculate(
                                layout_size(&window, &state),
                                window.scale_factor(),
                                &state,
                                &layout_config,
                            )
                            .content,
                            proxy_main.clone(),
                            ctx,
                            is_incog,
                            std::sync::Arc::clone(&shared_dl_dir),
                            &state,
                            &browser_args,
                            false,
                        );
                        let wv = match built {
                            Ok(wv) => wv,
                            Err(e) => {
                                unsafe {
                                    let _ = pending.deferral.Complete();
                                }
                                state.tab_manager.close_tab(&tab_id);
                                tracing::error!("handoff tab build: {}", e);
                                continue;
                            }
                        };
                        if !handoff_new_window(&wv, &pending.args, pending.deferral, false) {
                            state.tab_manager.close_tab(&tab_id);
                            tracing::warn!("handoff tab SetNewWindow failed");
                            continue;
                        }
                        let hwnd = webview_hwnd(&wv);
                        content_views.insert(tab_id.clone(), wv);
                        track_content_hwnd(hwnd, &tab_id, &mut content_hwnds);
                        if state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str()) {
                            state.clear_held_content();
                        }
                        queue_session_save(&rt, &proxy_main, &mut next_session_save_id, &mut pending_session_save);
                        state.push_state_to_chrome(&chrome);
                        if disposition == Some(false) {
                            continue;
                        }
                        apply_layout(
                            &chrome,
                            chrome_hwnd,
                            &content_views,
                            &state,
                            &layout_config,
                            &window,
                        );
                    }
                }
            }

            Event::UserEvent(AppEvent::PopupDismiss { id }) => {
                if auto_pip_prompt.as_ref().is_some_and(|p| p.id == id) {
                    auto_pip_prompt = None;
                } else if let Some(p) = popups.get_mut(&id).filter(|p| p.is_pip()) {
                    let active = p.opener_tab_id() == state.tab_manager.active_tab_id.as_deref();
                    p.request_pip_close(id, &proxy_main, &rt, active);
                } else {
                    close_popup(&mut popups, id);
                }
            }

            Event::UserEvent(AppEvent::PopupClose { id }) => {
                // The opener may already have gone into the background again while
                // WebView2 was dispatching pagehide. Only re-enter after teardown.
                let reopen = popups.get(&id)
                    .filter(|p| p.closing_on_return && !state.minimized)
                    .and_then(PopupWindow::opener_tab_id)
                    .filter(|op| state.tab_manager.active_tab_id.as_deref() != Some(*op))
                    .map(str::to_owned);
                close_popup(&mut popups, id);
                #[cfg(windows)]
                if let Some(op) = reopen.filter(|_| !popups.values().any(PopupWindow::is_pip)) {
                    if let Some(wv) = content_views.get(&op) {
                        check_auto_pip(wv, op, auto_pip_generation, proxy_main.clone());
                    }
                }
            }

            Event::UserEvent(AppEvent::PipPermission { id, choice }) => {
                #[cfg(windows)]
                if auto_pip_prompt.as_ref().is_some_and(|p| p.id == id) {
                    let Some(p) = auto_pip_prompt.take() else { return };
                    let Some(wv) = content_views.get(&p.tab_id) else { return };
                    if wv.url().ok().and_then(|url| normalize_webview_origin(&url)).as_ref() != Some(&p.origin) {
                        return;
                    }
                    if matches!(choice.as_str(), "once" | "allow") {
                        enter_approved_pip(wv, &p.origin);
                    }
                    if !state.tab_manager.tab_is_incognito(&p.tab_id) && matches!(choice.as_str(), "allow" | "block") {
                        let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::SetSitePermission {
                            origin: p.origin, permission: "auto_pip".into(), value: choice,
                        }));
                    }
                    return;
                }
                let Some(p) = popups.get_mut(&id) else { return };
                let Some(origin) = p.permission_origin.take() else { return };
                if !p.incognito && matches!(choice.as_str(), "allow" | "block") {
                    let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::SetSitePermission {
                        origin, permission: "auto_pip".into(), value: choice.clone(),
                    }));
                }
                if choice == "block" {
                    p.request_pip_close(id, &proxy_main, &rt, false);
                } else {
                    layout_popup(p);
                }
            }

            Event::UserEvent(AppEvent::PopupDrag { id }) => {
                let _wd_pause = pause_watchdog();
                if let Some(p) = auto_pip_prompt.as_ref().filter(|p| p.id == id) {
                    let _ = p.window.drag_window();
                } else if let Some(p) = popups.get(&id) {
                    let _ = p.window.drag_window();
                }
            }

            Event::UserEvent(AppEvent::PopupReturnToTab { id }) => {
                let opener = popups
                    .get(&id)
                    .and_then(|p| p.opener_tab_id().map(str::to_owned));
                if let Some(p) = popups.get_mut(&id) {
                    p.request_pip_close(id, &proxy_main, &rt, false);
                }
                bring_window_to_foreground(&window);
                if let Some(tab_id) = opener {
                    if let Some(url) = tab_id.strip_prefix("__app__:").filter(|url| app_panel_views.contains_key(*url)) {
                        let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::AppPanelSelect {
                            url: url.to_owned(),
                        }));
                    } else if let Some(tab) = state.tab_manager.get_tab(&tab_id) {
                        if tab.workspace_id != state.tab_manager.active_workspace_id {
                            let _ = proxy_main.send_event(AppEvent::Chrome(
                                ChromeCommand::SwitchWorkspace {
                                    id: tab.workspace_id.clone(),
                                },
                            ));
                        }
                        if state.tab_manager.active_tab_id.as_deref() != Some(tab_id.as_str()) {
                            let _ = proxy_main.send_event(AppEvent::Chrome(
                                ChromeCommand::SwitchTab { id: tab_id },
                            ));
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::PopupUrlChanged { id, url }) => {
                if let Some(p) = popups.get(&id) {
                    if p.is_pip() {
                        return;
                    }
                    let (host, secure) = popup_origin(&url);
                    let host_js = serde_json::to_string(&host).unwrap_or_default();
                    let _ = p.bar.evaluate_script(&format!(
                        "window.__popup&&window.__popup.setOrigin({},{})",
                        host_js, secure
                    ));
                }
            }

            Event::UserEvent(AppEvent::Shortcut { code }) => {
                run_shortcut(code as usize, &proxy_main, &state);
            }

            Event::UserEvent(AppEvent::SaveSession { id }) => {
                if pending_session_save == Some(id) {
                    pending_session_save = None;
                    save_session(&state);
                }
            }

            Event::UserEvent(AppEvent::AppPanelSleep { id }) => {
                if id == app_panel_sleep_id
                    && !state.app_sidebar_open
                    && state.settings.performance.memory_saver_enabled
                {
                    app_panel_sleep_id = 0;
                    app_panel_sleep_task = None;
                    let count = app_panel_views.len();
                    app_panel_views.retain(|panel_url, view| {
                        let keep = view_has_pip(&app_panel_id(panel_url)) || view
                            .url()
                            .is_ok_and(|url| tab_notifications_allowed(&url, &state.settings));
                        #[cfg(windows)]
                        if !keep {
                            let pid = app_panel_id(panel_url);
                            dismiss_tab_permissions(&pid, &chrome);
                            dismiss_tab_native_dialogs(&pid, &chrome, true, true);
                        }
                        #[cfg(not(windows))]
                        let _ = panel_url;
                        keep
                    });
                    app_panel_suspended.retain(|url| app_panel_views.contains_key(url));
                    reconcile_media_controls(
                        &mut media_controls,
                        &content_views,
                        &suspended_tabs,
                        &app_panel_views,
                        &app_panel_suspended,
                        &rt,
                        &proxy_main,
                        state.settings.privacy.https_only,
                    );
                    tracing::debug!("app_panel_sleep: released {} view(s)", count - app_panel_views.len());
                }
            }

            Event::UserEvent(AppEvent::SyncPush) => {
                sync_queued = false;
                if state.leave_replaced_account(&chrome) {
                    follow_account(&rt, &proxy_main, &state, &mut sync_engine, false, !new_window);
                }
                push_cloud_sync(&state, &mut sync_dirty, sync_engine.as_ref(), !new_window);
            }

            Event::UserEvent(AppEvent::BrowserProcessExited {
                exit_code,
                incognito,
            }) => {
                if incognito {
                    tracing::warn!(
                        target: "ventus::content",
                        exit_code,
                        "incognito WebView2 browser process exited unexpectedly — resetting incognito context only"
                    );
                    let incog_ids: Vec<String> = state
                        .tab_manager
                        .tabs
                        .iter()
                        .filter(|t| state.tab_manager.tab_is_incognito(&t.id))
                        .map(|t| t.id.clone())
                        .collect();
                    for id in incog_ids {
                        discard_content_view(
                            &id,
                            &chrome,
                            &mut content_views,
                            &mut content_hwnds,
                            &mut suspended_tabs,
                            &mut load_watches,
                            &mut state,
                        );
                    }
                    reconcile_media_controls(
                        &mut media_controls,
                        &content_views,
                        &suspended_tabs,
                        &app_panel_views,
                        &app_panel_suspended,
                        &rt,
                        &proxy_main,
                        state.settings.privacy.https_only,
                    );
                    renew_incognito_profile(
                        &data_dir,
                        &state.settings,
                        &mut incognito_data_dir,
                        &mut incognito_web_context,
                        &mut incognito_ubol,
                    );
                    if let Some(active_id) = state.tab_manager.active_tab_id.clone() {
                        if state.tab_manager.tab_is_incognito(&active_id) {
                            let active_url = state
                                .tab_manager
                                .get_tab(&active_id)
                                .map(|t| t.url.clone())
                                .unwrap_or_default();
                            if !active_url.is_empty() && !active_url.starts_with("neura://") {
                                let layout = AppLayout::calculate(
                                    layout_size(&window, &state),
                                    window.scale_factor(),
                                    &state,
                                    &layout_config,
                                );
                                if let Ok(wv) = build_content_webview(
                                    &window,
                                    &active_id,
                                    &active_url,
                                    layout.content,
                                    proxy_main.clone(),
                                    incognito_web_context.as_mut().unwrap(),
                                    true,
                                    std::sync::Arc::clone(&shared_dl_dir),
                                    &state,
                                    &browser_args,
                                    false,
                                ) {
                                    #[cfg(windows)]
                                    let hwnd = webview_hwnd(&wv);
                                    content_views.insert(active_id.clone(), wv);
                                    state.tab_manager.wake_tab(&active_id);
                                    begin_native_load(&mut state, &chrome, &active_id);
                                    #[cfg(windows)]
                                    track_content_hwnd(hwnd, &active_id, &mut content_hwnds);
                                    apply_layout(
                                        &chrome,
                                        chrome_hwnd,
                                        &content_views,
                                        &state,
                                        &layout_config,
                                        &window,
                                    );
                                    load_url_or_gate_ubol(
                                        &content_views,
                                        &active_id,
                                        &active_url,
                                        &state,
                                        &mut normal_ubol,
                                        &mut incognito_ubol,
                                        ubol_dir.as_deref(),
                                        &window,
                                        &proxy_main,
                                        &rt,
                                        &mut incognito_web_context,
                                        &shared_dl_dir,
                                        &browser_args,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                    );
                                }
                            }
                        }
                    }
                    apply_layout(
                        &chrome,
                        chrome_hwnd,
                        &content_views,
                        &state,
                        &layout_config,
                        &window,
                    );
                    state.push_state_to_chrome(&chrome);
                    return;
                }
                if browser_relaunching {
                    return;
                }
                browser_relaunching = true;
                tracing::error!(
                    target: "ventus::content",
                    exit_code,
                    new_window,
                    "WebView2 browser process exited unexpectedly — recovering"
                );
                let _ = window.set_visible(false);
                #[cfg(windows)]
                destroy_popup_shadow();
                #[cfg(windows)]
                native_inspector::close_all();
                let mut should_relaunch = false;
                if !new_window {
                    save_window_size(&window, &mut state, custom_maximized);
                    save_session(&state);
                    push_cloud_sync(&state, &mut sync_dirty, sync_engine.as_ref(), !new_window);
                    close_secondary_windows(&data_dir);
                    let marker = data_dir.join("browser_crash_relaunch.txt");
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    should_relaunch = should_relaunch_after_browser_crash(&marker, now_ms, 30_000);
                }
                #[cfg(windows)]
                {
                    let _ = auth_window.take();
                    clear_pending_popups(false);
                    clear_inflight_popups(false);
                }
                popups.clear();
                close_chrome_controller(&chrome);
                normal_ubol.close_pages();
                incognito_ubol.close_pages();
                #[cfg(windows)]
                legacy_hosts.clear();
                main_watchdog.shutdown();
                shutdown_webview2(
                    crash_sentinel.as_deref(),
                    &[webview_data_dir.as_path(), incognito_data_dir.as_path()],
                    &mut content_views,
                    &mut content_hwnds,
                    &mut app_panel_views,
                    &mut content_web_context,
                    &mut incognito_web_context,
                );
                wipe_incognito(&data_dir, &state);
                finish_cloud_sync(&rt, sync_engine.take().map(cloud::engine::Engine::finish));
                if !new_window {
                    if should_relaunch {
                        relaunch_self(true);
                    } else {
                        tracing::error!(
                            target: "ventus::content",
                            "skipping auto-relaunch after repeated WebView2 browser crashes within 30s"
                        );
                        show_startup_error(
                            "Ventus's browser engine crashed repeatedly and could not recover automatically.\n\nYour tabs were saved — please reopen Ventus to restore your session.",
                        );
                    }
                }
                clear_media_controls(&mut media_controls);
                exit_now();
            }

            Event::UserEvent(AppEvent::WakeFlush) => {}

            Event::UserEvent(AppEvent::ContentProcessFailed { tab_id, fatal }) => {
                if handle_ubol_counter_process_failed(
                    &tab_id,
                    fatal,
                    &mut normal_ubol,
                    &mut incognito_ubol,
                ) {
                    return;
                }
                if tab_id == "__chrome__" {
                    tracing::error!(
                        target: "ventus::content",
                        fatal,
                        "chrome UI renderer process failed"
                    );
                    if fatal {
                        chrome_ready_done = false;
                        #[cfg(windows)]
                        dismiss_all_native_dialogs(&chrome);
                        reset_chrome_layout_caches();
                        if !reload_chrome_html(&chrome) {
                            tracing::error!(
                                target: "ventus::content",
                                "failed to reload chrome UI after renderer crash — escalating to browser relaunch"
                            );
                            let _ = proxy_main.send_event(AppEvent::BrowserProcessExited {
                                exit_code: -1,
                                incognito: false,
                            });
                        }
                    }
                    return;
                }
                tracing::warn!(
                    target: "ventus::content",
                    tab = %tab_id,
                    fatal,
                    "content process failed"
                );
                let url = state
                    .tab_manager
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .map(|t| t.url.clone())
                    .unwrap_or_default();
                if url.is_empty() || url.starts_with("neura://") {
                    return;
                }
                // Auto-report renderer crashes (cooldown-gated so a crash loop can't spam). A
                // fatal exit vs. an unresponsive renderer are reported as distinct kinds.
                if state.settings.privacy.auto_crash_report
                    && cloud::config::is_configured()
                    && Instant::now() >= renderer_report_at
                {
                    renderer_report_at = Instant::now() + RENDERER_REPORT_COOLDOWN;
                    let kind = if fatal {
                        "renderer_crash"
                    } else {
                        "renderer_unresponsive"
                    };
                    let page = if state.tab_manager.tab_is_incognito(&tab_id) {
                        "[incognito]".to_string()
                    } else {
                        crate::utils::url::log_url(&url)
                    };
                    let msg = format!("content process failed (fatal={fatal}) on {page}");
                    let report = app::build_report(&state, kind, msg, String::new());
                    rt.spawn(async move {
                        let _ = cloud::report::send(report).await;
                    });
                }
                if !fatal {
                    if let Some(wv) = content_views.get(&tab_id) {
                        let active = state.tab_manager.active_tab_id.as_deref()
                            == Some(tab_id.as_str());
                        wake_content_webview(wv);
                        if active {
                            let _ = wv.focus();
                            if state
                                .tab_manager
                                .get_tab(&tab_id)
                                .map(|tab| tab.status == crate::browser::tab::TabStatus::Loading)
                                .unwrap_or(false)
                            {
                                watch_load(
                                    &rt,
                                    &proxy_main,
                                    &mut load_watches,
                                    &mut load_watch_next,
                                    tab_id.clone(),
                                    url,
                                );
                            }
                        }
                        apply_layout(
                            &chrome,
                            chrome_hwnd,
                            &content_views,
                            &state,
                            &layout_config,
                            &window,
                        );
                        return;
                    }
                }
                if state.tab_manager.active_tab_id.as_deref() != Some(tab_id.as_str()) {
                    teardown_content_view(
                        &tab_id,
                        &chrome,
                        &mut content_views,
                        &mut content_hwnds,
                        &mut suspended_tabs,
                        &mut load_watches,
                        &mut state,
                        &mut media_controls,
                        &rt,
                        &proxy_main,
                    );
                    state.load_progress.remove(&tab_id);
                    return;
                }
                teardown_content_view(
                    &tab_id,
                    &chrome,
                    &mut content_views,
                    &mut content_hwnds,
                    &mut suspended_tabs,
                    &mut load_watches,
                    &mut state,
                    &mut media_controls,
                    &rt,
                    &proxy_main,
                );
                let layout = AppLayout::calculate(
                    layout_size(&window, &state),
                    window.scale_factor(),
                    &state,
                    &layout_config,
                );
                let is_incog = state.tab_manager.tab_is_incognito(&tab_id);
                let ctx = if is_incog {
                    incognito_web_context.as_mut().unwrap()
                } else {
                    content_web_context.as_mut().unwrap()
                };
                match build_content_webview(
                    &window,
                    &tab_id,
                    &url,
                    layout.content,
                    proxy_main.clone(),
                    ctx,
                    is_incog,
                    std::sync::Arc::clone(&shared_dl_dir),
                    &state,
                    &browser_args,
                    false,
                ) {
                    Ok(wv) => {
                        #[cfg(windows)]
                        let hwnd = webview_hwnd(&wv);
                        restore_startup_cookies(
                            &wv,
                            is_incog,
                            &startup_cookies,
                            &mut cookies_restored,
                        );
                        content_views.insert(tab_id.clone(), wv);
                        finish_content_view_insert(&mut state, &chrome, &tab_id, &mut pending_wake_build);
                        begin_native_load(&mut state, &chrome, &tab_id);
                        #[cfg(windows)]
                        track_content_hwnd(hwnd, &tab_id, &mut content_hwnds);
                        apply_layout(
                            &chrome,
                            chrome_hwnd,
                            &content_views,
                            &state,
                            &layout_config,
                            &window,
                        );
                        load_url_or_gate_ubol(
                            &content_views,
                            &tab_id,
                            &url,
                            &state,
                            &mut normal_ubol,
                            &mut incognito_ubol,
                            ubol_dir.as_deref(),
                            &window,
                            &proxy_main,
                            &rt,
                            &mut incognito_web_context,
                            &shared_dl_dir,
                            &browser_args,
                            &mut load_watches,
                            &mut load_watch_next,
                        );
                    }
                    Err(e) => tracing::error!("recover content process: {}", e),
                }
            }

            Event::UserEvent(AppEvent::CoverWatchdog { id }) => {
                if id == cover_watch_id && state.content_cover_open {
                    let blank_for = state.content_cover_since.map(|since| since.elapsed()).unwrap_or_default();
                    // ContentFirstPaint lifts the cover once the page draws something. Until
                    // then a loading page is still blank, so keep the spinner up to the stall cap.
                    if active_navigation_held_for_ubol(&state, &normal_ubol, &incognito_ubol)
                        || (blank_for < Duration::from_secs(LOAD_STALL_AFTER)
                            && active_tab_loading(&state))
                    {
                        arm_cover_watch(&rt, &proxy_main, &mut cover_watch_id);
                        return;
                    }
                    state.set_content_cover(&chrome, false);
                    apply_layout(
                        &chrome,
                        chrome_hwnd,
                        &content_views,
                        &state,
                        &layout_config,
                        &window,
                    );
                }
            }

            Event::UserEvent(AppEvent::ContentFirstPaint { tab_id }) => {
                let is_active =
                    state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str());
                let loading = state
                    .tab_manager
                    .get_tab(&tab_id)
                    .map(|tab| tab.status == crate::browser::tab::TabStatus::Loading)
                    .unwrap_or(false);
                if is_active && (state.content_cover_open || loading)
                    && !active_navigation_held_for_ubol(&state, &normal_ubol, &incognito_ubol)
                {
                    if state.content_cover_open {
                        state.set_content_cover(&chrome, false);
                    }
                    apply_layout(
                        &chrome,
                        chrome_hwnd,
                        &content_views,
                        &state,
                        &layout_config,
                        &window,
                    );
                    #[cfg(windows)]
                    {
                        let layout = AppLayout::calculate(
                            layout_size(&window, &state),
                            window.scale_factor(),
                            &state,
                            &layout_config,
                        );
                        nudge_active_content(
                            &content_views,
                            &content_hwnds,
                            &state,
                            layout,
                        );
                    }
                }
            }

            Event::UserEvent(AppEvent::MediaHover { tab_id, hover }) => {
                if state.settings.downloads.media_detection && state.settings.downloads.media_hover_button
                    && state.tab_manager.active_tab_id.as_ref() == Some(&tab_id)
                    && !state.content_fullscreen && !chrome_owns_content(&state)
                {
                    let idm = !state.tab_manager.tab_is_incognito(&tab_id) && idm_path().is_some();
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura?.mediaHover({},{},{idm})",
                        serde_json::json!(tab_id), serde_json::json!(hover)
                    ));
                }
            }
            Event::UserEvent(AppEvent::MediaChoices { tab_id, page, token, choices }) => {
                if state.settings.downloads.media_detection && state.tab_manager.active_tab().is_some_and(|tab| tab.id == tab_id && tab.url == page) {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura?.mediaChoices({},{token},{choices})", serde_json::json!(tab_id)
                    ));
                }
            }
            Event::UserEvent(AppEvent::MediaSource { tab_id, page, url, token, action, stream, stem, browser }) => {
                let idm = action == MediaAction::Idm;
                let settle = |message: &'static str| {
                    let event = if action == MediaAction::Qualities {
                        AppEvent::MediaChoices {
                            tab_id: tab_id.clone(),
                            page: page.clone(),
                            token,
                            choices: serde_json::json!(message),
                        }
                    } else {
                        AppEvent::MediaStopped(token, Some(message))
                    };
                    let _ = proxy_main.send_event(event);
                };
                if !state.settings.downloads.media_detection
                    || !state
                        .tab_manager
                        .active_tab()
                        .is_some_and(|tab| tab.id == tab_id && tab.url == page)
                {
                    settle("This media is no longer available.");
                } else {
                    let incognito = state.tab_manager.tab_is_incognito(&tab_id);
                    let source = browser::media_stream::source_url(&page, &url).filter(|u| {
                        !(state.settings.privacy.https_only
                            && state.trust.lock().unwrap().upgrade(u.as_str()).is_some())
                    });
                    if browser && source.is_none() && !url.starts_with("blob:") {
                        settle("The media link is blocked or no longer available.");
                    } else if browser && action == MediaAction::Save {
                        let ready = content_views.get(&tab_id).and_then(|wv| {
                            let key = MEDIA_IPC_KEYS.with(|m| m.borrow().get(&tab_id).cloned())?;
                            let js = media_command(&key, serde_json::json!([token, "commit", stem]));
                            MEDIA_NATIVE.with(|m| {
                                m.borrow_mut().entry(tab_id.clone()).or_default().push(url, stem, token);
                            });
                            let proxy = proxy_main.clone();
                            let owner = tab_id.clone();
                            run_in_page(wv, &js, false, move |reply| {
                                if reply != "true" {
                                    cancel_media_intent(&owner, token);
                                    let _ = proxy.send_event(AppEvent::MediaStopped(token, Some("The player changed. Try the download again.")));
                                }
                            }).ok()
                        });
                        if ready.is_none() {
                            cancel_media_intent(&tab_id, token);
                            settle("This media is no longer available.");
                        }
                    } else if (stream && (idm || incognito)) || (idm && incognito) {
                        settle("Stream downloads require a regular workspace.");
                    } else if action == MediaAction::Qualities {
                        if let Some(job) = media_probe.take() {
                            job.abort();
                        }
                        let source = source.filter(|_| stream);
                        let https_only = state.settings.privacy.https_only
                            && source.as_ref().is_some_and(|u| u.scheme() == "https");
                        let allow_local = source
                            .as_ref()
                            .is_some_and(browser::media_stream::is_local_url);
                        let proxy = proxy_main.clone();
                        media_probe = Some(rt.spawn(async move {
                            let choices = if let Some(source) = source {
                                match browser::media_stream::qualities(
                                    &source,
                                    allow_local,
                                    https_only,
                                )
                                .await
                                {
                                    Ok(heights) => serde_json::json!(heights),
                                    Err(message) => serde_json::json!(message),
                                }
                            } else {
                                serde_json::json!([])
                            };
                            let _ = proxy.send_event(AppEvent::MediaChoices {
                                tab_id,
                                page,
                                token,
                                choices,
                            });
                        }));
                    } else if let Some(source) =
                        source.filter(|_| stream || !matches!(action, MediaAction::Height(_)))
                    {
                        let allow_local = browser::media_stream::is_local_url(&source);
                        let https_only =
                            state.settings.privacy.https_only && source.scheme() == "https";
                        let origin = MEDIA_ASSETS.with(|m| m.borrow().get(&tab_id)?.referrer(&source));
                        start_media_download(
                            &state,
                            incognito,
                            source,
                            stem,
                            origin,
                                action,
                            stream,
                            allow_local,
                            https_only,
                            token,
                            &chrome,
                            &rt,
                            &proxy_main,
                        );
                    } else {
                        settle("The media link is blocked or no longer available.");
                    }
                }
            }
            #[cfg(windows)]
            Event::UserEvent(AppEvent::DownloadRequested { id }) => {
                let prefs = shared_dl_dir
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                prepare_download(id, prefs, &rt, &proxy_main);
            }

            #[cfg(windows)]
            Event::UserEvent(AppEvent::DownloadReady {
                id,
                target,
                overwrite,
                accel,
                referer,
            }) => {
                if target.is_none() {
                    let _ = chrome.evaluate_script("window.__neura?.mediaStopped(null, null)");
                }
                start_download(id, target, overwrite, accel, referer, &rt, &proxy_main);
                release_parked_views();
            }

            Event::UserEvent(AppEvent::WebNotification {
                tab_id,
                id,
                title,
                body,
                icon,
                origin,
                silent,
            }) => {
                if state.tab_manager.tab_is_incognito(&tab_id) {
                    tracing::info!(
                        target: "ventus::notifications",
                        tab = %tab_id,
                        reason = "incognito",
                        "web notification ignored"
                    );
                    return;
                }
                let view = notification_view(&tab_id, &content_views, &app_panel_views);
                let Some(origin) = allowed_notification_origin(&origin, view, &state.settings) else {
                    tracing::info!(
                        target: "ventus::notifications",
                        tab = %tab_id,
                        reason = "permission_or_origin",
                        "web notification ignored"
                    );
                    return;
                };
                if !notification_limiter.allow(&origin, Instant::now()) {
                    tracing::warn!(
                        target: "ventus::notifications",
                        tab = %tab_id,
                        origin = %origin,
                        reason = "rate_limited",
                        "web notification ignored"
                    );
                    return;
                }
                taskbar_attention.request(&window, silent);
                tracing::info!(
                    target: "ventus::notifications",
                    tab = %tab_id,
                    origin = %origin,
                    title_chars = title.chars().count(),
                    body_chars = body.chars().count(),
                    "web notification requested"
                );
                let tab = state.tab_manager.get_tab(&tab_id);
                let site = notification_site_label(&origin);
                let icons =
                    notification_icons(&icon, &origin, tab.and_then(|t| t.favicon.as_deref()));
                let proxy_ready = proxy_main.clone();
                rt.spawn(async move {
                    let icon = cache_notification_icon(icons).await;
                    let _ = proxy_ready.send_event(AppEvent::WebNotificationReady {
                        tab_id,
                        id,
                        title,
                        body,
                        site,
                        icon,
                        origin,
                        silent,
                    });
                });
            }
            Event::UserEvent(
                edge @ (AppEvent::ContentEdgePeek { .. } | AppEvent::WindowEdgePeek),
            ) => {
                // Pages can't know where they sit in the window, so the edge check lives here:
                // only the active tab, flush with the window's left edge, may open the sidebar.
                // The top bar opens from the native watch alone; pages only report the left edge.
                let is_active = match &edge {
                    AppEvent::ContentEdgePeek { tab_id } => {
                        !state.top_bar_auto_hides()
                            && state.tab_manager.active_tab_id.as_deref() == Some(tab_id.as_str())
                    }
                    _ => true,
                };
                let at_window_edge = AppLayout::calculate(
                    layout_size(&window, &state),
                    window.scale_factor(),
                    &state,
                    &layout_config,
                )
                .content
                .x
                    <= 0;
                if is_active && at_window_edge {
                    let _ = handle_app_event_inner(
                        AppEvent::Chrome(ChromeCommand::DragEdgePeek),
                        &mut state,
                        &chrome,
                    );
                }
            }
            Event::UserEvent(AppEvent::ChatGptResponseReady { tab_id, origin }) => {
                if state.tab_manager.tab_is_incognito(&tab_id) {
                    return;
                }
                let view = notification_view(&tab_id, &content_views, &app_panel_views);
                if allowed_notification_origin(&origin, view, &state.settings).as_deref()
                    == Some("https://chatgpt.com")
                {
                    taskbar_attention.request(&window, false);
                }
            }
            Event::UserEvent(AppEvent::WebNotificationReady {
                tab_id,
                id,
                title,
                body,
                site,
                icon,
                origin,
                silent,
            }) => {
                if state.tab_manager.tab_is_incognito(&tab_id) {
                    return;
                }
                let view = notification_view(&tab_id, &content_views, &app_panel_views);
                if allowed_notification_origin(&origin, view, &state.settings).is_none() {
                    return;
                }
                tracing::info!(
                    target: "ventus::notifications",
                    tab = %tab_id,
                    site = %site,
                    has_icon = !icon.is_empty(),
                    "web notification ready"
                );
                let proxy_click = proxy_main.clone();
                let proxy_close = proxy_main.clone();
                let (tc, ic) = (tab_id.clone(), id.clone());
                let (td, idd) = (tab_id.clone(), id.clone());
                notify::show(
                    &id,
                    &title,
                    &body,
                    &site,
                    &icon,
                    silent,
                    Box::new(move || {
                        let _ = proxy_click.send_event(AppEvent::NotificationClicked {
                            tab_id: tc.clone(),
                            id: ic.clone(),
                        });
                    }),
                    Box::new(move || {
                        let _ = proxy_close.send_event(AppEvent::NotificationClosed {
                            tab_id: td.clone(),
                            id: idd.clone(),
                        });
                    }),
                );
            }
            Event::UserEvent(AppEvent::WebNotificationClose { id, .. }) => {
                tracing::info!(target: "ventus::notifications", id = %id, "web notification closed");
                notify::hide(&id);
            }
            Event::UserEvent(AppEvent::ShowWindow) => {
                bring_window_to_foreground(&window);
                let (lock, cv) = &*show_ack;
                if let Ok(mut v) = lock.lock() {
                    *v = v.wrapping_add(1);
                    cv.notify_all();
                }
            }
            Event::UserEvent(AppEvent::MediaSessionUpdate(mut update)) => {
                let Some(wv) = notification_view(&update.tab_id, &content_views, &app_panel_views) else {
                    return;
                };
                if update.state == smtc::MediaPlaybackState::Playing
                    && !update.tab_id.starts_with("__app__:")
                {
                    let tab_playing = state
                        .tab_manager
                        .get_tab(&update.tab_id)
                        .is_some_and(|t| t.native_audio || t.is_media_active);
                    if !tab_playing && webview_is_playing_audio(wv) == Some(false) {
                        return;
                    }
                }
                if state.tab_manager.tab_is_incognito(&update.tab_id) {
                    update.title = "Ventus".to_string();
                    update.artist.clear();
                    update.album.clear();
                    update.artwork.clear();
                }
                if let Some(mc) = media_controls.as_mut() {
                    let req = mc.update(update);
                    spawn_smtc_artwork(&rt, &proxy_main, state.settings.privacy.https_only, req);
                }
            }
            Event::UserEvent(AppEvent::MediaArtworkReady { tab_id, url, png }) => {
                if let Some(mc) = media_controls.as_mut() {
                    mc.apply_artwork(&tab_id, &url, png.as_deref());
                }
            }
            Event::UserEvent(AppEvent::MediaKeyAction { action }) => {
                if let Some(tab_id) = media_controls
                    .as_ref()
                    .and_then(|mc| mc.active_tab())
                    .map(str::to_string)
                {
                    if let Some(wv) = notification_view(&tab_id, &content_views, &app_panel_views) {
                        eval_page_as_click(wv, &format!(
                            "window.__neuraMediaAction&&window.__neuraMediaAction({})",
                            serde_json::to_string(&action).unwrap_or_default()
                        ));
                    }
                }
            }
            Event::UserEvent(AppEvent::NotificationClicked { tab_id, id }) => {
                tracing::info!(
                    target: "ventus::notifications",
                    tab = %tab_id,
                    id = %id,
                    "web notification clicked"
                );
                bring_window_to_foreground(&window);
                taskbar_attention.clear(&window);
                if let Some(url) = tab_id.strip_prefix("__app__:") {
                    if app_panel_views.contains_key(url) {
                        let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::AppPanelSelect {
                            url: url.to_string(),
                        }));
                    }
                } else if state.tab_manager.active_tab_id.as_deref() != Some(tab_id.as_str())
                {
                    if let Some(tab) = state.tab_manager.get_tab(&tab_id) {
                        if tab.workspace_id != state.tab_manager.active_workspace_id {
                            let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::SwitchWorkspace {
                                id: tab.workspace_id.clone(),
                            }));
                        }
                        let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::SwitchTab {
                            id: tab_id.clone(),
                        }));
                    }
                }
                if let Some(wv) = notification_view(&tab_id, &content_views, &app_panel_views) {
                    eval_page_as_click(wv, &format!(
                        "window.__neuraNotifClick&&window.__neuraNotifClick({})",
                        serde_json::to_string(&id).unwrap_or_default()
                    ));
                }
            }
            Event::UserEvent(AppEvent::NotificationClosed { tab_id, id }) => {
                tracing::info!(
                    target: "ventus::notifications",
                    tab = %tab_id,
                    id = %id,
                    "web notification dismissed"
                );
                if let Some(wv) = notification_view(&tab_id, &content_views, &app_panel_views) {
                    eval_page(wv, &format!(
                        "window.__neuraNotifClose&&window.__neuraNotifClose({})",
                        serde_json::to_string(&id).unwrap_or_default()
                    ));
                }
            }
            Event::UserEvent(AppEvent::Chrome(ChromeCommand::CloseContextMenu)) => {
                context_menu_subframe_tab = None;
                clear_pending_context_menu();
            }

            #[cfg(windows)]
            Event::UserEvent(AppEvent::LegacyDialog {
                tab_id,
                instance,
                popup,
            }) => {
                legacy::dialog_changed(&mut legacy_hosts, &tab_id, instance, popup);
            }

            Event::UserEvent(AppEvent::Chrome(ChromeCommand::CloseTab { id }))
                if close_gate.tab_close_must_wait(
                    &id,
                    &state,
                    &content_views,
                    &suspended_tabs,
                    &window,
                    &chrome,
                    &rt,
                    &proxy_main,
                ) => {}
            Event::UserEvent(mut app_event) => {
                if let AppEvent::MenuMedia { menu, media } = app_event {
                    let Some(menu) = take_waiting_menu(menu, media) else { return };
                    app_event = menu;
                }
                let mut agent_navigation = None;
                let mut agent_activation = None;
                let mut agent_command = None;
                let mut app_event = if let AppEvent::AgentRequest(request) = app_event {
                    let pending = state.ai_pending_tools.clone();
                    let run = agent_log::id(request.generation);
                    if request.generation != ai_generation.load(Ordering::SeqCst) {
                        tracing::debug!(target:"ventus::ai::agent",run,"stale request ignored");
                        pending.lock().unwrap().remove(&request.id);
                        return;
                    }
                    if !pending.lock().unwrap().contains_key(&request.id) {
                        return;
                    }
                    // Before the pause check, so it cannot push out a request the assistant has on hold.
                    if request.outside.is_some() && agent_log::busy(request.generation) {
                        agent_reply(&pending, &request.id,
                            agent_json!({"agent_error":"The assistant in Ventus is working. Try again when it is done."}));
                        return;
                    }
                    // The question whether a message box is open goes on next to a paused step.
                    if agent_paused && !matches!(request.operation, AgentOperation::Dialog(None)) {
                        tracing::debug!(target:"ventus::ai::agent",run,"request paused");
                        held_agent_request = Some(request);
                        return;
                    }
                    let AgentRequest { id, tab, operation, outside: outside_app, .. } = request;
                    // An outside app starts on whatever tab the user has open.
                    let tab = if tab.is_empty() {
                        state.tab_manager.active_tab_id.clone().unwrap_or_default()
                    } else { tab };
                    let reply = |value| agent_reply(&pending, &id, value);
                    // Only static reasons from this dispatch table, never page or provider strings.
                    let fail = |message: &'static str| {
                        tracing::debug!(target:"ventus::ai::agent",run,reason=message,"dispatch rejected");
                        reply(agent_json!({"agent_error":message}));
                    };
                    let Some(target) = state.tab_manager.get_tab(&tab) else {
                        fail("The target tab was closed.");
                        return;
                    };
                    if target.workspace_id != state.tab_manager.active_workspace_id
                        || state.tab_manager.tab_is_incognito(&tab)
                        || utils::url::is_chatgpt_sign_in_url(&target.url) {
                        fail("This tab is outside the current browser task.");
                        return;
                    }
                    // AppState strips tracking fields. Bind actions to the actual document URL.
                    let document_url = content_views.get(&tab)
                        .and_then(|view| view.url().ok())
                        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
                        .unwrap_or_else(|| target.url.clone());
                    if utils::url::is_chatgpt_sign_in_url(&document_url) {
                        fail("Sign-in pages are unavailable to the browser agent.");
                        return;
                    }
                    // Every way an outside app reaches a page or the user's data comes through here.
                    let rules = &state.settings.ai.outside;
                    let blocked = outside_app.is_some()
                        && (rules.blocks(&document_url) || rules.blocks(&target.url));
                    if outside_app.is_some() {
                        let front = state.tab_manager.active_tab_id.as_ref() == Some(&tab);
                        let refused = match &operation {
                            AgentOperation::Protocol("DOM.setFileInputFiles", _) if !rules.files => Some(TURNED_OFF),
                            AgentOperation::Snapshot(true) | AgentOperation::List("bookmarks" | "downloads")
                                if !rules.personal => Some(TURNED_OFF),
                            AgentOperation::Navigate { url, new_tab, .. }
                                if rules.blocks(url) || (blocked && !new_tab) => Some(BLOCKED),
                            // Opening a new tab goes through `Activate` for the tab that is already open.
                            AgentOperation::Activate(_) if blocked && !front => Some(BLOCKED),
                            AgentOperation::Protocol(..) | AgentOperation::Console | AgentOperation::Dialog(_)
                                | AgentOperation::History { .. } if blocked => Some(BLOCKED),
                            _ => None,
                        };
                        if let Some(reason) = refused {
                            fail(reason);
                            return;
                        }
                    }
                    let active = state.tab_manager.active_tab_id.as_ref() == Some(&tab);
                    if !active && matches!(&operation, AgentOperation::Protocol(..) | AgentOperation::History { .. } | AgentOperation::Navigate { .. }) {
                        fail("The active tab changed. Return to the task tab to continue.");
                        return;
                    }
                    match operation {
                        AgentOperation::Activate(expected) => {
                            // An app does not know the full address of a blocked page.
                            if !blocked && document_url != expected && utils::url::clean_tracking_url(&document_url) != expected {
                                fail("Page changed during approval.");
                                return;
                            }
                            if active {
                                reply(agent_json!(true));
                                return;
                            }
                            agent_activation = Some((id,tab.clone()));
                            AppEvent::Chrome(ChromeCommand::SwitchTab { id:tab })
                        }
                        AgentOperation::Snapshot(history) => {
                            let mut snapshot = build_agent_snapshot(&state, Some(&tab), history);
                            snapshot.page_url = document_url;
                            if outside_app.is_some() {
                                snapshot.hide(rules);
                            }
                            reply(agent_json!(snapshot));
                            return;
                        }
                        // The user chose never to be asked, except for what only they can do and
                        // for coming back after a Stop.
                        AgentOperation::Review(_, prompt) if outside_app.is_some()
                            && rules.ask == crate::config::OutsideAsk::Never
                            && !(outside_stopped && prompt["kind"] == "outside")
                            && !matches!(prompt["kind"].as_str(), Some("login" | "verify" | "ask_user")) => {
                            if prompt["kind"] == "outside" {
                                outside_shown = true;
                                let name = agent_json!(outside_app);
                                let _ = chrome.evaluate_script(&format!("window.__neura.outsideAgentStarted({name})"));
                            }
                            reply(agent_json!("all"));
                            return;
                        }
                        AgentOperation::Review(..) if outside_app.is_some() && state.content_fullscreen => {
                            fail("Ventus is in full screen, so it cannot ask the user. Ask them to leave full screen first.");
                            return;
                        }
                        AgentOperation::Review(details, prompt) => {
                            agent_approval = Some(id.clone());
                            if outside_app.is_some() {
                                outside_shown = true;
                                if !state.ai_sidebar_open {
                                    let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::ToggleAiSidebar));
                                }
                                taskbar_attention.request(&window, false);
                            }
                            let data = agent_json!({"id":id, "details":details, "prompt":prompt, "outside":outside_app});
                            if chrome.evaluate_script(&format!("window.__neura.reviewAgentAction({data})")).is_err() {
                                agent_approval = None;
                                fail("Could not show the approval request.");
                            }
                            return;
                        }
                        AgentOperation::List(what) => {
                            reply(match what {
                                "bookmarks" => state.cached_bookmarks.iter().filter(|b| outside_app.is_none() || !rules.blocks(&b.url))
                                    .map(|b| agent_json!({"title":b.title,"url":b.url})).collect(),
                                "downloads" => state.downloads.downloads.iter().rev()
                                    .filter(|d| !d.incognito && (outside_app.is_none() || !rules.blocks(&d.url)))
                                    .map(|d| agent_json!({"file":d.filename,"status":d.status,"path":d.local_path,
                                        "received_bytes":d.received_bytes,"total_bytes":d.total_bytes})).collect(),
                                _ => state.tab_manager.workspaces.iter().filter(|w| !w.is_incognito)
                                    .map(|w| agent_json!({"workspace_id":w.id,"name":w.name,
                                        "active":w.id == state.tab_manager.active_workspace_id})).collect(),
                            });
                            return;
                        }
                        AgentOperation::Dialog(answer) => {
                            #[cfg(windows)]
                            reply(agent_dialog(&tab, answer, &chrome));
                            #[cfg(not(windows))]
                            drop((answer, reply(AgentValue::Null)));
                            return;
                        }
                        AgentOperation::Console => {
                            // Both would use the same connection to the page, and one would switch the other off.
                            if state.devtools_tabs.contains(&tab) {
                                fail("The developer tools are open in this tab. Ask the user to close them first.");
                                return;
                            }
                            #[cfg(windows)]
                            if content_views.get(&tab).is_some_and(|view| active
                                && outside_tools::console(view, pending.clone(), id.clone()).is_ok()) {
                                return;
                            }
                            fail("Open a loaded web page in the target tab to continue.");
                            return;
                        }
                        AgentOperation::Command(command) => {
                            agent_command = Some(id);
                            AppEvent::Chrome(command)
                        }
                        AgentOperation::Resolve(input) => {
                            let https_only = state.settings.privacy.https_only;
                            let target = app::resolve_navigation_target(&input, &mut state, https_only);
                            reply(agent_json!({"url":target.url,"search":target.is_search}));
                            return;
                        }
                        AgentOperation::Protocol(method, params) => {
                            if let Some(view) = content_views.get(&tab) {
                                let allowed = view.url().is_ok_and(|url| (url.starts_with("https://") || url.starts_with("http://"))
                                    && !utils::url::is_chatgpt_sign_in_url(url.as_str()));
                                #[cfg(windows)]
                                if allowed && agent_protocol(view, method, params, pending.clone(), id.clone()).is_ok() {
                                    return;
                                }
                            }
                            fail("Open a loaded web page in the target tab to continue.");
                            return;
                        }
                        AgentOperation::History { back, from } => {
                            if let Some(view) = content_views.get(&tab) {
                                if document_url == from && !target.is_neura_page() {
                                    let result = if back { view.go_back() } else { view.go_forward() };
                                    if result.is_ok() {
                                        reply(agent_json!({"dispatched":true,"tab_id":tab}));
                                        return;
                                    }
                                }
                            }
                            fail("Tab history is unavailable or the page changed.");
                            return;
                        }
                        AgentOperation::Navigate { url, new_tab, from } => {
                            if !new_tab && app::legacy_allowed(&state, &url, true) {
                                fail("Legacy Mode requires manual navigation.");
                                return;
                            }
                            if !blocked && document_url != from {
                                fail("Page changed during approval.");
                                return;
                            }
                            agent_navigation = Some(id);
                            AppEvent::Chrome(if new_tab { ChromeCommand::OpenInNewTab { url } }
                                else { ChromeCommand::Navigate { url } })
                        }
                    }
                } else { app_event };
                #[cfg(windows)]
                if let AppEvent::DownloadDone { id, .. } = &app_event {
                    ACCEL_DOWNLOADS.with(|m| m.borrow_mut().remove(id));
                    release_parked_views();
                }
                if let AppEvent::DownloadNavigation { tab_id, source, .. } = &app_event {
                    clear_load_watches(&mut load_watches, tab_id);
                    if let Some(id) = tab_id.strip_prefix("popup:").and_then(|v| v.parse().ok()) {
                        if !source.starts_with("http") {
                            let _ = proxy_main.send_event(AppEvent::PopupClose { id });
                        }
                    }
                }
                if let AppEvent::UbolExtensionEnabled { generation, incognito, extension_id } = &app_event {
                    let gate = if *incognito { &mut incognito_ubol } else { &mut normal_ubol };
                    if !gate.running || gate.generation != *generation { return; }
                    let context = if *incognito { incognito_web_context.as_mut() } else { content_web_context.as_mut() };
                    let result = match (extension_id.as_deref(), context) {
                        (Some(id), Some(context)) => build_ubol_probe(&window, context, id, &gate.sites, *incognito, *generation, &proxy_main),
                        _ => Err(anyhow::anyhow!("ad blocker could not be enabled")),
                    };
                    match result {
                        Ok(probe) => gate.probe = Some(probe),
                        Err(error) => {
                            tracing::warn!(target: "ventus::ubol", %error, "ubol: readiness probe failed");
                            let _ = proxy_main.send_event(AppEvent::UbolSyncComplete { generation: *generation, incognito: *incognito, ready: false });
                        }
                    }
                    return;
                }
                let ubol_result = match &app_event {
                    AppEvent::UbolSyncComplete { generation, incognito, ready } => Some((*generation, *incognito, *ready, true)),
                    AppEvent::UbolSyncTimeout { generation, incognito, stuck } => Some((*generation, *incognito, false, *stuck)),
                    _ => None,
                };
                if let Some((generation, incognito, ready, done)) = ubol_result {
                    let gate = if incognito { &mut incognito_ubol } else { &mut normal_ubol };
                    if let (true, Some(dir)) = (done && ubol_needs_reinstall(gate, generation, ready), ubol_dir.as_deref()) {
                        tracing::warn!(target: "ventus::ubol", generation, "ubol: reused copy did not become ready; reinstalling");
                        gate.probe = None;
                        // Only the normal profile reuses a copy, and chrome shares that profile.
                        start_ubol_sync(gate, incognito, ubol_sites(&state, incognito), &chrome, None, dir, &proxy_main, &rt);
                        return;
                    }
                    let retried = gate.failed;
                    let changed = if done { finish_ubol_sync(gate, generation, !ready) } else { release_late_ubol(gate, generation) };
                    if changed {
                        if !ready && !retried {
                            let _ = chrome.evaluate_script("window.__neura&&window.__neura.showError('Ad blocker is not ready yet, so pages may show ads. Ventus will keep trying.')");
                        } else if ready && retried {
                            let _ = chrome.evaluate_script("window.__neura&&window.__neura.showSuccess('Ad blocker is ready. Reload the page to apply it.')");
                        }
                        // The exception list changed while this sync ran (e.g. Pause, then
                        // Resume right away). Sync the new list before loading the held pages,
                        // or they load with the old one and the change looks ignored.
                        let wanted = ubol_sites(&state, incognito);
                        if ubol_needs_resync(gate, &wanted, state.settings.privacy.ad_blocker_enabled) {
                            let owner = gate.owner.iter().cloned()
                                .chain(gate.reloads.keys().cloned())
                                .find(|id| content_views.contains_key(id));
                            if let Some(owner) = owner {
                                if ensure_ubol_ready(gate, incognito, wanted, &content_views, &owner, ubol_dir.as_deref(), &proxy_main, &rt) {
                                    tracing::info!(target: "ventus::ubol", "ubol: exceptions changed during sync; syncing again before loading");
                                    return;
                                }
                            }
                        }
                        // Fail open on a bounded timeout, with an explicit warning instead of a blank page.
                        load_ubol_pending_pages(gate, &content_views, &state, &rt, &proxy_main, &mut load_watches, &mut load_watch_next);
                        if !incognito {
                            for url in held_app_panels.drain() {
                                if let Some(wv) = app_panel_views.get(&url) {
                                    let _ = wv.load_url(&url);
                                }
                            }
                        }
                        // The held page only starts loading now: give it the full blank-page budget.
                        if state.content_cover_open {
                            state.content_cover_since = Some(Instant::now());
                        }
                    }
                    return;
                }
                if let AppEvent::BlockedCount { tab_id, count } = &app_event {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura&&window.__neura.setBlockedCount({},{})",
                        serde_json::json!(tab_id),
                        serde_json::json!(count)
                    ));
                    return;
                }
                if let AppEvent::ContentBlurReady {
                    seq,
                    more_pending,
                    ..
                } = &mut app_event
                {
                    let seq = *seq;
                    if seq != 0 {
                        let (is_current, needs_retry) = {
                            let mut gate = BLUR_CAPTURE_GATE
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            (gate.is_current(seq), gate.finish(seq))
                        };
                        if needs_retry {
                            *more_pending = dispatch_blur_capture(
                                &state,
                                &content_views,
                                &chrome,
                                &proxy_main,
                                &rt,
                            );
                        }
                        if !is_current {
                            return;
                        }
                    }
                }
                if let AppEvent::UbolDisabled { generation, incognito } = &app_event {
                    let gate = if *incognito { &mut incognito_ubol } else { &mut normal_ubol };
                    if finish_ubol_disable(gate, *generation) {
                        tracing::info!(target: "ventus::ubol", generation = *generation, "ubol: disabled");
                        // If it was switched back on meanwhile, start it now that the
                        // disable can no longer land after the enable.
                        sync_active_ubol(&content_views, &state, ubol_dir.as_deref(), &mut normal_ubol, &mut incognito_ubol, &proxy_main, &rt);
                    }
                    return;
                }
                if matches!(
                    &app_event,
                    AppEvent::Chrome(ChromeCommand::ToggleFullscreen)
                ) {
                    let now = Instant::now();
                    if last_fullscreen_toggle
                        .map(|last| now.duration_since(last) < Duration::from_millis(250))
                        .unwrap_or(false)
                    {
                        return;
                    }
                    last_fullscreen_toggle = Some(now);
                }

                if let AppEvent::ContentLoadStalled { tab_id, url, watch } = &app_event {
                    let key = app::load_key(tab_id, url);
                    if load_watches.get(&key).copied() != Some(*watch) {
                        return;
                    }
                    load_watches.remove(&key);
                }
                if let AppEvent::ContentBlackProbe { tab_id, url, watch } = &app_event {
                    // Validate the watch is still current, but DO NOT consume it: if the probe
                    // decides not to act (page committed, or not yet black), the full 6s stall
                    // timer must still be allowed to fire on this same load.
                    let key = app::load_key(tab_id, url);
                    if load_watches.get(&key).copied() != Some(*watch) {
                        return;
                    }
                }
                if let AppEvent::ContentLoadEnd { tab_id, url, nav_id, .. } = &app_event {
                    if state.is_stale_nav_id(tab_id, *nav_id) {
                        return;
                    }
                    if state.content_fullscreen {
                        if let Some(wv) = content_views.get(tab_id.as_str()) {
                            sync_content_fullscreen_flag(wv, true);
                        }
                    }
                    // Snapshot cookies after page loads into our isolated store (throttled so
                    // redirect chains / rapid browsing don't run full-profile COM cookie dumps
                    // on the UI thread back-to-back; periodic timer + shutdown still flush all).
                    if !url.starts_with("neura://") && !state.tab_manager.tab_is_incognito(tab_id) {
                        let due = last_cookie_snap_at
                            .map_or(true, |t| t.elapsed() >= Duration::from_secs(15));
                        if due {
                            if let Some(wv) = content_views.get(tab_id.as_str()) {
                                last_cookie_snap_at = Some(Instant::now());
                                browser::cookie_manager::trigger_save(wv, cookie_tx.clone());
                            }
                        }
                    }
                }
                if let AppEvent::ContentNavigationFailed {
                    tab_id,
                    url,
                    nav_id,
                    ..
                } = &app_event
                {
                    if !state.is_stale_nav_id(tab_id, *nav_id) {
                        load_watches.remove(&app::load_key(
                            tab_id,
                            &crate::utils::url::clean_tracking_url(url),
                        ));
                    }
                }
                let quiet_nav_event = repeated_native_load_start(&state, &app_event)
                    || stale_canceled_nav_failure(&state, &app_event);
                if let AppEvent::ContentLoadStart {
                    tab_id,
                    url,
                    native,
                    nav_id,
                } = &app_event
                {
                    #[cfg(windows)]
                    if *native && *nav_id != 0
                        && !state.is_stale_nav_id(tab_id, *nav_id)
                        && state.native_nav_ids.get(tab_id) != Some(nav_id)
                    {
                        dismiss_tab_permissions(tab_id, &chrome);
                        dismiss_tab_native_dialogs(tab_id, &chrome, false, true);
                        close_gate.on_tab_navigated(tab_id, &state, &window, &chrome, &proxy_main);
                    }
                    if *native && !quiet_nav_event {
                        watch_load(
                            &rt,
                            &proxy_main,
                            &mut load_watches,
                            &mut load_watch_next,
                            tab_id.clone(),
                            crate::utils::url::clean_tracking_url(url),
                        );
                    }
                }
                let persist_session = should_save_session(&app_event);
                let is_save_settings = matches!(
                    &app_event,
                    AppEvent::Chrome(
                        ChromeCommand::SaveSettings { .. } | ChromeCommand::BrowseDownloadFolder
                    )
                );
                let theme_changed = matches!(
                    &app_event,
                    AppEvent::Chrome(ChromeCommand::SaveSettings { key, .. }) if key == "theme"
                );
                let progress_tab_id = match &app_event {
                    AppEvent::ContentLoadProgress { tab_id, .. } => Some(tab_id.clone()),
                    _ => None,
                };
                let load_end_tab_id = match &app_event {
                    AppEvent::ContentLoadEnd { tab_id, .. } => Some(tab_id.clone()),
                    _ => None,
                };
                let defer_session = matches!(&app_event, AppEvent::ContentMetadata { .. });
                let nav_state_event = matches!(
                    &app_event,
                    AppEvent::ContentLoadStart { .. }
                        | AppEvent::ContentLoadEnd { .. }
                        | AppEvent::ContentNav { .. }
                        | AppEvent::ContentNavState { .. }
                        | AppEvent::ContentNavigationFailed { .. }
                );
                #[cfg(windows)]
                if let AppEvent::Chrome(ChromeCommand::PermissionDecision { id, origin, permission, decision }) = &mut app_event {
                    if !permission_request_matches(id, origin, permission) {
                        return;
                    }
                    // Like Chromium, an Incognito choice holds for this request only: saving it
                    // would also list the site in the regular profile's permissions.
                    let incognito = permission_request_tab(id)
                        .is_some_and(|tab| state.tab_manager.tab_is_incognito(&tab));
                    if incognito && (decision == "allow" || decision == "block") {
                        decision.push_str("_once");
                    }
                }
                let auth_terminal = matches!(
                    &app_event,
                    AppEvent::AuthApplied { .. } | AppEvent::AuthError { .. }
                );
                let mut sync_kinds = cloud_sync_kinds(&app_event);
                sync_kinds[cloud::engine::Kind::Tabs as usize] |= persist_session;
                let auth_applied = matches!(&app_event, AppEvent::AuthApplied { .. });
                #[cfg(windows)]
                let permission_settings_changed = matches!(
                    &app_event,
                    AppEvent::Chrome(
                        ChromeCommand::SetSitePermission { .. }
                            | ChromeCommand::SetDefaultPermission { .. }
                    ) | AppEvent::Synced { .. }
                ) || matches!(
                    &app_event,
                    AppEvent::Chrome(ChromeCommand::PermissionDecision { decision, .. })
                        if decision == "allow" || decision == "block"
                ) || matches!(
                    &app_event,
                    AppEvent::Chrome(ChromeCommand::SaveSettings { key, .. })
                        if key == "strict_permissions"
                );
                let perf_settings_changed = matches!(
                    &app_event,
                    AppEvent::Chrome(ChromeCommand::SaveSettings { key, .. })
                        if key == "memory_saver_enabled" || key == "always_keep_active_sites"
                );
                let cover_before = state.content_cover_open;
                let app_was_open = state.app_sidebar_open;
                let shown_before = (!chrome_owns_content(&state))
                    .then(|| state.tab_manager.active_tab())
                    .flatten()
                    .filter(|tab| !tab.is_new_tab() && content_views.contains_key(&tab.id))
                    .map(|tab| (tab.id.clone(), state.tab_manager.tab_is_incognito(&tab.id)));
                let media_before = (state.settings.downloads.media_detection, state.settings.downloads.media_hover_button);
                let glass_before = state.settings.appearance.transparent_glass;
                if matches!(
                    &app_event,
                    AppEvent::Chrome(
                        ChromeCommand::ContentPointerDown
                            | ChromeCommand::SwitchTab { .. }
                            | ChromeCommand::SwitchTabOffset { .. }
                            | ChromeCommand::CloseTab { .. }
                            | ChromeCommand::NewTab
                            | ChromeCommand::SwitchWorkspace { .. }
                            | ChromeCommand::Navigate { .. }
                            | ChromeCommand::NavigateFromOverlay { .. }
                            | ChromeCommand::Reload
                            | ChromeCommand::HardReload
                            | ChromeCommand::Back
                            | ChromeCommand::Forward
                    )
                ) {
                    context_menu_subframe_tab = None;
                    clear_pending_context_menu();
                }
                if matches!(
                    &app_event,
                    AppEvent::Chrome(
                        ChromeCommand::Navigate { .. }
                            | ChromeCommand::NavigateFromOverlay { .. }
                            | ChromeCommand::Reload
                            | ChromeCommand::HardReload
                            | ChromeCommand::Back
                            | ChromeCommand::Forward
                    )
                ) {
                    if let Some(active) = state.tab_manager.active_tab_id.as_deref() {
                        clear_native_save_as_for_tab(active);
                    }
                }
                if let AppEvent::ContentContextMenu {
                    tab_id,
                    x,
                    y,
                    image_src,
                    from_subframe,
                    has_video,
                    video_in_pip,
                    media: None,
                    ..
                } = &mut app_event
                {
                    if *from_subframe {
                        let scale = window.scale_factor().max(0.5);
                        let zoom = app::tab_zoom(&state, tab_id).max(0.25);
                        *x /= scale * zoom;
                        *y /= scale * zoom;
                        context_menu_subframe_tab = Some(tab_id.clone());
                    } else {
                        context_menu_subframe_tab = None;
                        enrich_context_menu(tab_id, image_src, has_video, video_in_pip);
                    }
                    let key = MEDIA_IPC_KEYS.with(|m| m.borrow().get(tab_id).cloned());
                    let ask = state.settings.downloads.media_detection
                        && state.tab_manager.active_tab_id.as_ref() == Some(tab_id);
                    if let (true, Some(view), Some(key)) = (ask, content_views.get(tab_id), key) {
                        // A menu that is still open belongs to the right-click before this one.
                        let _ = chrome.evaluate_script("window.__neura?.closeContextMenu()");
                        let (tab, in_frame) = (tab_id.clone(), *from_subframe);
                        find_menu_media(view, &key, tab, in_frame, app_event, &proxy_main, &rt);
                        return;
                    }
                }
                #[cfg(windows)]
                let focus_native_dialog = if let AppEvent::NativeDialogPrompt { id, tab_id, .. } = &app_event {
                    if !is_native_dialog_pending(id) {
                        return;
                    }
                    bind_basic_auth_nav_context(id, &state);
                    is_tab_active_for_dialog(tab_id)
                } else {
                    false
                };
                if let AppEvent::AuthApplied { session, .. } = &app_event {
                    if sync_engine.as_ref().is_some_and(|engine| engine.uid != session.uid) {
                        leave_account(&state, &mut sync_engine);
                    }
                }
                let action_opt = handle_app_event_inner(app_event, &mut state, &chrome);
                // Reload, Back and Forward close the sidebar, and fullscreen hides it. Its strip has to
                // go before a load starts: the page's last frame stays on screen until the next page
                // has something to show.
                let stale = state.take_stale_sidebar_frost();
                if let Some(view) = stale.and_then(|id| content_views.get(&id)) {
                    eval_page(view, &sidebar_frost_script(false, false, 0.0));
                }
                #[cfg(windows)]
                {
                    sync_active_dialog_context(&state, &chrome);
                    if focus_native_dialog {
                        let _ = chrome.focus();
                    }
                }
                if media_before != (state.settings.downloads.media_detection, state.settings.downloads.media_hover_button) {
                    sync_media_setting(&state.settings.downloads, &content_views, &mut media_probe);
                }
                if let Some((id,tab)) = agent_activation {
                    let result = if state.tab_manager.active_tab_id.as_ref() == Some(&tab) {
                        agent_json!(true)
                    } else {
                        agent_json!({"agent_error":"Could not show the requested tab."})
                    };
                    agent_reply(&state.ai_pending_tools,&id,result);
                }
                if let Some(id) = agent_command {
                    agent_reply(&state.ai_pending_tools,&id,agent_json!({"tab_id":state.tab_manager.active_tab_id}));
                }
                if let Some(id) = agent_navigation {
                    let result = match &action_opt {
                        Some(TabAction::Create { tab_id, .. }) => agent_json!({"dispatched":true,"tab_id":tab_id}),
                        Some(TabAction::ContentNavigate(_)) => agent_json!({"dispatched":true,"tab_id":state.tab_manager.active_tab_id}),
                        _ => agent_json!({"agent_error":"Navigation was blocked."}),
                    };
                    agent_reply(&state.ai_pending_tools,&id,result);
                }
                if persist_session {
                    if defer_session {
                        queue_session_save(
                            &rt,
                            &proxy_main,
                            &mut next_session_save_id,
                            &mut pending_session_save,
                        );
                    } else {
                        save_session_after_batch = true;
                    }
                }
                let (new_hold, entered_new_tab) = state.update_held_content(shown_before);
                if entered_new_tab {
                    let _ = chrome.focus();
                }
                if let Some(hold_id) = new_hold {
                    let _ = chrome.evaluate_script(&format!(
                        "window.__neura&&window.__neura.ackNewtabHold({hold_id})"
                    ));
                    arm_newtab_hold_watch(&rt, &proxy_main, hold_id);
                }
                if perf_settings_changed {
                    let enabled = state.settings.performance.memory_saver_enabled;
                    let sites = &state.settings.performance.always_keep_active_sites;
                    let to_wake: Vec<String> = suspended_tabs
                        .iter()
                        .filter(|id| {
                            !enabled
                                || state
                                    .tab_manager
                                    .get_tab(id)
                                    .is_some_and(|tab| config::host_matches_keep_active(&tab.url, sites))
                        })
                        .cloned()
                        .collect();
                    let woke_any = !to_wake.is_empty();
                    for id in to_wake {
                        suspended_tabs.remove(&id);
                        if let Some(wv) = content_views.get(&id) {
                            resume_content_webview(wv);
                        }
                        state.tab_manager.wake_tab(&id);
                    }
                    if !enabled {
                        for url in app_panel_suspended.drain() {
                            if let Some(wv) = app_panel_views.get(&url) {
                                resume_content_webview(wv);
                            }
                        }
                    }
                    if woke_any {
                        state.push_state_to_chrome(&chrome);
                    }
                }
                if app_was_open && !state.app_sidebar_open {
                    if let Some(task) = app_panel_sleep_task.take() {
                        task.abort();
                    }
                    app_panel_sleep_task = Some(arm_app_panel_sleep(
                        &rt,
                        &proxy_main,
                        &mut app_panel_sleep_id,
                    ));
                } else if !app_was_open && state.app_sidebar_open {
                    if let Some(task) = app_panel_sleep_task.take() {
                        task.abort();
                    }
                    app_panel_sleep_id = app_panel_sleep_id.wrapping_add(1).max(1);
                }
                #[cfg(windows)]
                {
                    let glass_changed = glass_before != state.settings.appearance.transparent_glass;
                    if theme_changed {
                        let theme = webview_theme(&state.settings.appearance.theme);
                        for wv in content_views.values() {
                            let _ = wv.set_theme(theme);
                        }
                        for popup in popups.values() {
                            popup.sync_theme(theme);
                        }
                    }
                    if theme_changed || glass_changed {
                        let active = set_window_surface(
                            &window,
                            webview_theme(&state.settings.appearance.theme),
                            state.settings.appearance.transparent_glass,
                            state.content_fullscreen,
                        );
                        if state.settings.appearance.transparent_glass {
                            clear_chrome_background(&chrome);
                        }
                        if state.glass_active != active {
                            state.glass_active = active;
                            state.push_state_to_chrome(&chrome);
                        }
                    }
                }
                #[cfg(not(windows))]
                let _ = (theme_changed, glass_before);
                #[cfg(windows)]
                if permission_settings_changed {
                    set_permission_policy(&state.settings);
                    sync_live_profile_permissions(&chrome, &content_views, &state);
                }
                #[cfg(windows)]
                if auth_terminal {
                    auth_window = None;
                }
                #[cfg(not(windows))]
                let _ = auth_terminal;
                follow_account(&rt, &proxy_main, &state, &mut sync_engine, auth_applied, !new_window);
                if state.auth.is_some() && sync_kinds.contains(&true) {
                    for (dirty, changed) in sync_dirty.iter_mut().zip(sync_kinds) {
                        *dirty |= changed;
                    }
                    queue_cloud_sync(&rt, &proxy_main, &mut sync_queued);
                }
                clear_stale_cover(&mut state, &chrome, pending_wake_build.as_ref());
                let cover_cleared = cover_before && !state.content_cover_open;
                if let Some(tab_id) = load_end_tab_id {
                    let still_loading = state
                        .tab_manager
                        .get_tab(&tab_id)
                        .map(|tab| tab.status == crate::browser::tab::TabStatus::Loading)
                        .unwrap_or(false);
                    if still_loading {
                        tracing::warn!(
                            target: "ventus::nav",
                            tab = %tab_id,
                            "ContentLoadEnd left tab Loading (in-page redirect mismatch) — finalizing from native completion"
                        );
                        app::finalize_completed_load(&mut state, &chrome, &tab_id);
                    }
                    clear_load_watches(&mut load_watches, &tab_id);
                    let done = state
                        .tab_manager
                        .get_tab(&tab_id)
                        .map(|tab| tab.status == crate::browser::tab::TabStatus::Complete)
                        .unwrap_or(false)
                        && !state.native_loads.contains_key(&tab_id);
                    if done {
                        restored_tabs.remove(&tab_id);
                    }
                }
                if let Some(tab_id) = progress_tab_id {
                    if state
                        .tab_manager
                        .get_tab(&tab_id)
                        .map(|tab| tab.status != crate::browser::tab::TabStatus::Loading)
                        .unwrap_or(true)
                    {
                        clear_load_watches(&mut load_watches, &tab_id);
                    }
                }
                // Keep the shared download dir in sync whenever any setting is saved.
                if is_save_settings {
                    if let Ok(mut guard) = shared_dl_dir.lock() {
                        *guard = download_prefs_from_settings(&state.settings);
                    }
                }
                if nav_state_event && !quiet_nav_event {
                    refresh_nav_buttons(&chrome, &content_views, &mut state);
                }
                if let Some(action) = action_opt {
                    if let TabAction::WebShortcut { action, tab_id, url, title, favicon } = &action {
                        let action = *action;
                        let create = action == crate::ui::events::WebShortcutAction::Create;
                        let (links_tx, links_rx) = tokio::sync::oneshot::channel();
                        // A sleeping tab cannot list its icons; the site's usual ones still work.
                        if let Some(view) = content_views
                            .get(tab_id)
                            .filter(|_| create && !suspended_tabs.contains(tab_id))
                        {
                            let _ = run_in_page(
                                view,
                                browser::web_shortcut::ICON_LINKS_JS,
                                false,
                                move |links| {
                                    let _ = links_tx.send(links);
                                },
                            );
                        }
                        let (url, title, favicon) = (url.clone(), title.clone(), favicon.clone());
                        let data_dir = data_dir.clone();
                        let proxy = proxy_main.clone();
                        rt.spawn(async move {
                            // A frozen page never answers.
                            let links = tokio::time::timeout(Duration::from_secs(1), links_rx)
                                .await
                                .ok()
                                .and_then(|links| serde_json::from_str(&links.ok()?).ok())
                                .unwrap_or_default();
                            let icon = if create {
                                browser::web_shortcut::fetch_icon(&url, links, favicon).await
                            } else {
                                None
                            };
                            let page = url.clone();
                            let Ok((done, exists)) = tokio::task::spawn_blocking(move || {
                                browser::web_shortcut::run(
                                    action,
                                    &page,
                                    &title,
                                    icon.as_ref(),
                                    &data_dir,
                                )
                            })
                            .await
                            else {
                                return;
                            };
                            let message = done.map(|done| {
                                done.map_err(|error| {
                                    tracing::warn!(target: "ventus::shortcut", ?action, %error, "desktop shortcut failed");
                                    let verb = if create { "create" } else { "remove" };
                                    format!("Could not {verb} the desktop shortcut for this page")
                                })
                            });
                            let _ = proxy.send_event(AppEvent::WebShortcutChecked {
                                url,
                                exists,
                                message,
                            });
                        });
                        return;
                    }
                    if let TabAction::LoadFileIcons(keys) = &action {
                        let keys = keys.clone();
                        let proxy = proxy_main.clone();
                        // Shell icon handlers can be slow (or load third-party DLLs), so they
                        // never run on the event loop thread.
                        let _ = std::thread::Builder::new()
                            .name("file-icons".into())
                            .spawn(move || {
                                let icons = load_file_icons(&keys);
                                let _ = proxy.send_event(AppEvent::FileIconsLoaded { icons });
                            });
                        return;
                    }
                    if let TabAction::FetchSearchSuggestions {
                        q,
                        id,
                        engine,
                        region,
                    } = &action
                    {
                        if let Some(task) = search_suggestion_task.take() {
                            task.abort();
                        }
                        if let Some(client) = search_suggestion_client.clone() {
                            let q = q.clone();
                            let id = *id;
                            let engine = engine.clone();
                            let region = region.clone();
                            let proxy = proxy_main.clone();
                            search_suggestion_task = Some(rt.spawn(async move {
                                let items = browser::omnibox::fetch_queries(
                                    &client, &engine, &q, &region,
                                )
                                .await
                                .unwrap_or_default();
                                let _ = proxy.send_event(AppEvent::SearchSuggestionsLoaded {
                                    q,
                                    id,
                                    items,
                                });
                            }));
                        }
                        return;
                    }
                    // A user reload runs the ReloadContent path, but as a real Chrome reload.
                    let (action, user_reload) = match action {
                        TabAction::UserReload { tab_id, url, bypass_cache } => {
                            (TabAction::ReloadContent { tab_id, url }, Some(bypass_cache))
                        }
                        action => (action, None),
                    };
                    let (action, frost) = match action {
                        TabAction::SidebarFrost { tab_id, stop, show, light } => {
                            (TabAction::SyncSidebarClip, Some((tab_id, stop, show, light)))
                        }
                        action => (action, None),
                    };
                    if matches!(action, TabAction::SyncClipOnly | TabAction::SyncSidebarClip | TabAction::SyncSidebarWidth) {
                        let layout = AppLayout::calculate(
                            layout_size(&window, &state),
                            window.scale_factor(),
                            &state,
                            &layout_config,
                        );
                        if matches!(action, TabAction::SyncSidebarWidth) {
                            if let Some(view) = state
                                .tab_manager
                                .active_tab_id
                                .as_ref()
                                .and_then(|id| content_views.get(id))
                            {
                                set_content_bounds(view, layout.content);
                            }
                            if layout.devtools.is_some() {
                                sync_devtools_layout(&chrome, layout);
                            }
                        }
                        sync_chrome_clip(chrome_hwnd, &state, layout, &window);
                        #[cfg(windows)]
                        {
                            // The sidebar goes above the page before the page shows under it, and
                            // the page is whole again before it goes back on top.
                            let repaint = matches!(action, TabAction::SyncClipOnly);
                            let sidebar_first = state.sidebar_floats();
                            if sidebar_first {
                                sync_content_z_order(&content_views, chrome_hwnd, &state, repaint);
                            }
                            sync_content_clip(&content_views, &state, layout);
                            native_inspector::sync_hosted(&state, layout, chrome_hwnd);
                            if !sidebar_first {
                                sync_content_z_order(&content_views, chrome_hwnd, &state, repaint);
                            }
                        }
                        if let Some((tab_id, stop, show, light)) = frost {
                            let width = f64::from(layout_config.sidebar_expanded_w) * layout.scale_factor;
                            if let Some(view) = stop.and_then(|id| content_views.get(&id)) {
                                eval_page(view, &sidebar_frost_script(false, light, width));
                            }
                            if let Some((id, view)) =
                                tab_id.and_then(|id| content_views.get(&id).map(|view| (id, view)))
                            {
                                let proxy = proxy_main.clone();
                                let js = sidebar_frost_script(show, light, width);
                                let _ = run_in_page(view, &js, false, move |value| {
                                    let _ = proxy.send_event(if show {
                                        AppEvent::SidebarFrostReady {
                                            tab_id: id.clone(),
                                            ready: value == "true",
                                        }
                                    } else {
                                        AppEvent::SidebarFrostGone
                                    });
                                });
                            }
                        }
                        return;
                    }

                    let cover_before = state.content_cover_open;
                    let cover = action_content_cover(&action, &state, &content_views);
                    state.set_content_cover(&chrome, cover);
                    if cover {
                        arm_cover_watch(&rt, &proxy_main, &mut cover_watch_id);
                    }
                    let background_create = matches!(&action, TabAction::Create { tab_id, .. }
                        if state.tab_manager.active_tab_id.as_ref() != Some(tab_id));
                    let pure_non_layout_action = background_create || matches!(
                        action,
                        TabAction::CacheFavicon { .. }
                            | TabAction::ResolvePermission { .. }
                            | TabAction::ResolveNativeDialog(_)
                            | TabAction::SendReport(_)
                            | TabAction::ContentScript(_)
                            | TabAction::ContentScriptOnTab { .. }
                            | TabAction::SetTabMuted { .. }
                            | TabAction::ReadBlockedCount { .. }
                            | TabAction::ReadClipboardForOmnibox
                            | TabAction::WriteClipboardText(_)
                            | TabAction::EditPageText { .. }
                            | TabAction::ToggleVideoPip { .. }
                            | TabAction::FindInPage { .. }
                            | TabAction::SetZoom(_)
                            | TabAction::SetZoomFor { .. }
                            | TabAction::SetZoomAll(_)
                            | TabAction::SetDefaultZoom(_)
                            | TabAction::ExtendLoadWatch { .. }
                            | TabAction::DownloadControl { .. }
                            | TabAction::DownloadKeep { .. }
                            | TabAction::DownloadCancelAll
                            | TabAction::DownloadUpdate(_)
                            | TabAction::ApplyUpdate(_)
                            | TabAction::SaveImageAs { .. }
                            | TabAction::MediaButtonHover { .. }
                            | TabAction::DownloadMedia { .. }
                            | TabAction::CopyImageToClipboard { .. }
                            | TabAction::AppPanelReload
                    );
                    if !pure_non_layout_action
                        || cover_cleared
                        || state.content_cover_open != cover_before
                    {
                        apply_layout(
                            &chrome,
                            chrome_hwnd,
                            &content_views,
                            &state,
                            &layout_config,
                            &window,
                        );
                        sync_app_panel_views(
                            &app_panel_views,
                            &mut app_panel_suspended,
                            &state,
                            &window,
                            &layout_config,
                        );
                    }
                    let layout = AppLayout::calculate(
                        layout_size(&window, &state),
                        window.scale_factor(),
                        &state,
                        &layout_config,
                    );

                    let focus_spotlight = matches!(action, TabAction::FocusSpotlight);
                    // Retire helpers this event orphaned before any WebView is built: a helper
                    // modal disables the Ventus window, and WebView2 cannot focus into it.
                    #[cfg(windows)]
                    if !pure_non_layout_action {
                        legacy::retire_orphans(&mut legacy_hosts, &state);
                    }
                    match action {
                        TabAction::Legacy(command) => {
                            #[cfg(not(windows))]
                            let _ = command;
                            #[cfg(windows)]
                            if let Some(id) = state.tab_manager.active_tab_id.clone() {
                                if command == "open" {
                                    teardown_content_view(&id, &chrome, &mut content_views, &mut content_hwnds,
                                        &mut suspended_tabs, &mut load_watches, &mut state,
                                        &mut media_controls, &rt, &proxy_main);
                                    pending_wake_build = None;
                                    if let Some(tab) = state.tab_manager.get_tab(&id) {
                                        match legacy::Host::start(&window, tab, proxy_main.clone()) {
                                            Ok(host) => { legacy_hosts.insert(id, host); }
                                            Err(err) => {
                                                tracing::warn!("Legacy host failed to start: {err}");
                                                if let Some(instance) = tab.legacy {
                                                    let _ = proxy_main.send_event(AppEvent::LegacyUpdate {
                                                        tab_id: id, instance, page: None,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                    apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
                                } else if let Some(host) = legacy_hosts.get_mut(&id) {
                                    host.send(command);
                                }
                            }
                        }
                        TabAction::SyncClipOnly
                        | TabAction::SyncSidebarClip
                        | TabAction::SyncSidebarWidth
                        | TabAction::SidebarFrost { .. } => unreachable!(),
                        TabAction::FetchSearchSuggestions { .. }
                        | TabAction::LoadFileIcons(_)
                        | TabAction::WebShortcut { .. } => unreachable!(),
                        TabAction::UserReload { .. } => unreachable!(),
                        TabAction::CacheFavicon {
                            domain,
                            favicon_url,
                            page_url,
                        } => {
                            let proxy = proxy_main.clone();
                            rt.spawn(async move {
                                match browser::omnibox::fetch_favicon_data_uri(
                                    &favicon_url,
                                    &page_url,
                                )
                                .await
                                {
                                    Ok(data_uri) => {
                                        let _ = proxy.send_event(AppEvent::FaviconCached {
                                            domain,
                                            favicon_url,
                                            data_uri,
                                        });
                                    }
                                    Err(e) => {
                                        tracing::debug!(target: "ventus::favicon", error = %e, "favicon cache failed");
                                    }
                                }
                            });
                        }
                        TabAction::ResolvePermission { id, allow } => {
                            #[cfg(windows)]
                            resolve_permission(&id, allow);
                            #[cfg(not(windows))]
                            let _ = (id, allow);
                        }
                        TabAction::ResolveNativeDialog(ChromeCommand::ScriptDialogDecision {
                            ref id,
                            accept,
                            ..
                        }) if close_gate.resolve_dialog(
                            id,
                            accept,
                            &state,
                            &window,
                            &chrome,
                            &proxy_main,
                        ) => {}
                        TabAction::ResolveNativeDialog(cmd) => {
                            #[cfg(windows)]
                            resolve_native_dialog(cmd, &mut state, &chrome);
                            #[cfg(not(windows))]
                            let _ = cmd;
                        }
                        TabAction::SendReport(report) => {
                            let proxy_r = proxy_main.clone();
                            rt.spawn(async move {
                                match cloud::report::send(*report).await {
                                    Ok(()) => {
                                        tracing::info!(target: "ventus::report", "report uploaded");
                                        let _ = proxy_r.send_event(AppEvent::ReportSent { ok: true });
                                    }
                                    Err(e) => {
                                        tracing::warn!(target: "ventus::report", error = %e, "report upload failed");
                                        let _ = proxy_r.send_event(AppEvent::ReportSent { ok: false });
                                    }
                                }
                            });
                        }
                        TabAction::Create { tab_id, url } => {
                            if !url.starts_with("neura://") {
                                let is_incog = state.tab_manager.tab_is_incognito(&tab_id);
                                let ctx = if is_incog {
                                    incognito_web_context.as_mut().unwrap()
                                } else {
                                    content_web_context.as_mut().unwrap()
                                };
                                match build_content_webview(
                                    &window,
                                    &tab_id,
                                    &url,
                                    layout.content,
                                    proxy_main.clone(),
                                    ctx,
                                    is_incog,
                                    std::sync::Arc::clone(&shared_dl_dir),
                                    &state,
                                    &browser_args,
                                    false,
                                ) {
                                    Ok(wv) => {
                                        #[cfg(windows)]
                                        let hwnd = webview_hwnd(&wv);
                                        restore_startup_cookies(
                                            &wv,
                                            is_incog,
                                            &startup_cookies,
                                            &mut cookies_restored,
                                        );
                                        content_views.insert(tab_id.clone(), wv);
                                        #[cfg(windows)]
                                        track_content_hwnd(hwnd, &tab_id, &mut content_hwnds);
                                        if !background_create {
                                            apply_layout(
                                                &chrome,
                                                chrome_hwnd,
                                                &content_views,
                                                &state,
                                                &layout_config,
                                                &window,
                                            );
                                        }
                                        load_url_or_gate_ubol(
                                            &content_views,
                                            &tab_id,
                                            &url,
                                            &state,
                                            &mut normal_ubol,
                                            &mut incognito_ubol,
                                            ubol_dir.as_deref(),
                                            &window,
                                            &proxy_main,
                                            &rt,
                                            &mut incognito_web_context,
                                            &shared_dl_dir,
                                            &browser_args,
                                            &mut load_watches,
                                            &mut load_watch_next,
                                        );
                                    }
                                    Err(e) => tracing::error!("create content view: {}", e),
                                }
                            }
                        }
                        TabAction::Remove(id) => {
                            close_gate.on_tab_removed(&id, &state, &window, &chrome, &proxy_main);
                            teardown_content_view(
                                &id,
                                &chrome,
                                &mut content_views,
                                &mut content_hwnds,
                                &mut suspended_tabs,
                                &mut load_watches,
                                &mut state,
                                &mut media_controls,
                                &rt,
                                &proxy_main,
                            );
                            apply_layout(
                                &chrome,
                                chrome_hwnd,
                                &content_views,
                                &state,
                                &layout_config,
                                &window,
                            );
                        }
                        TabAction::RemoveMany(ids) => {
                            for id in ids {
                                close_gate.on_tab_removed(&id, &state, &window, &chrome, &proxy_main);
                                teardown_content_view(
                                    &id,
                                    &chrome,
                                    &mut content_views,
                                    &mut content_hwnds,
                                    &mut suspended_tabs,
                                    &mut load_watches,
                                    &mut state,
                                    &mut media_controls,
                                    &rt,
                                    &proxy_main,
                                );
                            }
                            apply_layout(
                                &chrome,
                                chrome_hwnd,
                                &content_views,
                                &state,
                                &layout_config,
                                &window,
                            );
                        }
                        TabAction::DropContent { tab_id } => {
                            close_gate.on_tab_removed(&tab_id, &state, &window, &chrome, &proxy_main);
                            #[cfg(windows)]
                            {
                                dismiss_tab_permissions(&tab_id, &chrome);
                                dismiss_tab_native_dialogs(&tab_id, &chrome, true, true);
                            }
                            if let Some(mc) = media_controls.as_mut() {
                                let req = mc.clear_tab(&tab_id);
                                spawn_smtc_artwork(&rt, &proxy_main, state.settings.privacy.https_only, req);
                            }
                            drop_content_view(&mut content_views, &tab_id);
                            state.clear_held_content_if(&tab_id);
                            content_hwnds.remove(&tab_id);
                            clear_load_watches(&mut load_watches, &tab_id);
                            apply_layout(
                                &chrome,
                                chrome_hwnd,
                                &content_views,
                                &state,
                                &layout_config,
                                &window,
                            );
                        }
                        TabAction::SyncViews | TabAction::FocusSpotlight => {
                            if let Some(active_id) = state.tab_manager.active_tab_id.clone() {
                                if !content_views.contains_key(&active_id) {
                                    if let Some(tab) = state.tab_manager.get_tab(&active_id) {
                                        let url = tab.url.clone();
                                        if tab.legacy.is_none() && !url.starts_with("neura://") {
                                            let rect = AppLayout::calculate(
                                                layout_size(&window, &state),
                                                window.scale_factor(),
                                                &state,
                                                &layout_config,
                                            )
                                            .content;
                                            let is_incog =
                                                state.tab_manager.tab_is_incognito(&active_id);
                                            let ctx = if is_incog {
                                                incognito_web_context.as_mut().unwrap()
                                            } else {
                                                content_web_context.as_mut().unwrap()
                                            };
                                            if let Ok(wv) = build_content_webview(
                                                &window,
                                                &active_id,
                                                &url,
                                                rect,
                                                proxy_main.clone(),
                                                ctx,
                                                is_incog,
                                                std::sync::Arc::clone(&shared_dl_dir),
                                                &state,
                                                &browser_args,
                                                false,
                                            ) {
                                                #[cfg(windows)]
                                                let hwnd = webview_hwnd(&wv);
                                                restore_startup_cookies(
                                                    &wv,
                                                    is_incog,
                                                    &startup_cookies,
                                                    &mut cookies_restored,
                                                );
                                                content_views.insert(active_id.clone(), wv);
                                                finish_content_view_insert(
                                                    &mut state,
                                                    &chrome,
                                                    &active_id,
                                                    &mut pending_wake_build,
                                                );
                                                #[cfg(windows)]
                                                track_content_hwnd(
                                                    hwnd,
                                                    &active_id,
                                                    &mut content_hwnds,
                                                );
                                                apply_layout(
                                                    &chrome,
                                                    chrome_hwnd,
                                                    &content_views,
                                                    &state,
                                                    &layout_config,
                                                    &window,
                                                );
                                                load_url_or_gate_ubol(
                                                    &content_views,
                                                    &active_id,
                                                    &url,
                                                    &state,
                                                    &mut normal_ubol,
                                                    &mut incognito_ubol,
                                                    ubol_dir.as_deref(),
                                                    &window,
                                                    &proxy_main,
                                                    &rt,
                                                    &mut incognito_web_context,
                                                    &shared_dl_dir,
                                                    &browser_args,
                                                    &mut load_watches,
                                                    &mut load_watch_next,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            if focus_spotlight {
                                let _ = chrome.focus();
                                let _ = chrome.evaluate_script(
                                    "window.__neura&&window.__neura.focusSpotlight&&window.__neura.focusSpotlight()",
                                );
                            }
                        }
                        TabAction::ContentScript(js) => {
                            if let Some(id) = &state.tab_manager.active_tab_id {
                                if let Some(wv) = content_views.get(id) {
                                    eval_page(wv, &js);
                                }
                            }
                        }
                        TabAction::CaptureContentBlur => {
                            if !dispatch_blur_capture(
                                &state,
                                &content_views,
                                &chrome,
                                &proxy_main,
                                &rt,
                            ) {
                                let _ = proxy_main.send_event(AppEvent::ContentBlurReady {
                                    data_url: String::new(),
                                    from_chrome: false,
                                    seq: 0,
                                    more_pending: false,
                                });
                            }
                        }
                        TabAction::ContentScriptOnTab { tab_id, js } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                eval_page(wv, &js);
                            }
                        }
                        TabAction::ReadBlockedCount { tab_id } => {
                            let incognito = state.tab_manager.tab_is_incognito(&tab_id);
                            let gate = if incognito { &mut incognito_ubol } else { &mut normal_ubol };
                            let context = if incognito { incognito_web_context.as_mut() } else { content_web_context.as_mut() };
                            if let (false, Some(true), Some(dir), Some(context), Some(url)) = (
                                gate.running,
                                gate.enabled,
                                ubol_dir.as_deref(),
                                context,
                                content_views.get(&tab_id).and_then(|wv| wv.url().ok()),
                            ) {
                                let id = browser::extensions::expected_ubol_id(dir);
                                if let Err(error) = ask_blocked_count(gate, &window, context, &id, &tab_id, &url, incognito, &proxy_main) {
                                    tracing::warn!(target: "ventus::ubol", %error, "ubol: blocked count unavailable");
                                }
                            }
                        }
                        TabAction::SetTabMuted { tab_id, muted } => {
                            if let Err(error) =
                                apply_tab_mute(&mut state, &content_views, &tab_id, muted)
                            {
                                tracing::warn!(target: "ventus::media", tab = %tab_id, %error, "could not change tab mute");
                            }
                            state.push_state_to_chrome(&chrome);
                        }
                        TabAction::ShowErrorPage { tab_id } => {
                            teardown_content_view(
                                &tab_id,
                                &chrome,
                                &mut content_views,
                                &mut content_hwnds,
                                &mut suspended_tabs,
                                &mut load_watches,
                                &mut state,
                                &mut media_controls,
                                &rt,
                                &proxy_main,
                            );
                            apply_layout(
                                &chrome,
                                chrome_hwnd,
                                &content_views,
                                &state,
                                &layout_config,
                                &window,
                            );
                        }
                        TabAction::ContentGoBack => {
                            if let Some(id) = &state.tab_manager.active_tab_id {
                                #[cfg(windows)]
                                dismiss_tab_native_dialogs(id, &chrome, false, true);
                                close_gate.on_tab_navigated(id, &state, &window, &chrome, &proxy_main);
                                if let Some(wv) = content_views.get(id) {
                                    wake_content_webview(wv);
                                    let _ = wv.go_back();
                                }
                            }
                        }
                        TabAction::ContentGoForward => {
                            if let Some(id) = &state.tab_manager.active_tab_id {
                                #[cfg(windows)]
                                dismiss_tab_native_dialogs(id, &chrome, false, true);
                                close_gate.on_tab_navigated(id, &state, &window, &chrome, &proxy_main);
                                if let Some(wv) = content_views.get(id) {
                                    wake_content_webview(wv);
                                    let _ = wv.go_forward();
                                }
                            }
                        }
                        TabAction::ReadClipboardForOmnibox => {
                            let text = read_clipboard_text().unwrap_or_default();
                            let json =
                                serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".into());
                            let _ = chrome.evaluate_script(&format!(
                                "window.__neura && window.__neura.applyClipboardPaste({})",
                                json
                            ));
                        }
                        TabAction::WriteClipboardText(text) => {
                            let _ = write_clipboard_text(&text, clipboard_owner);
                        }
                        TabAction::EditPageText { tab_id, editor_id, action } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                edit_page_text(wv, &editor_id, action);
                            }
                        }
                        TabAction::ToggleVideoPip { tab_id } => {
                            let from_subframe =
                                context_menu_subframe_tab.take().as_deref() == Some(tab_id.as_str());
                            if let Some(wv) = content_views.get(&tab_id) {
                                toggle_video_pip(wv, &tab_id, from_subframe);
                            } else {
                                clear_pending_context_menu_for_tab(&tab_id);
                            }
                        }
                        TabAction::FindInPage {
                            tab_id,
                            query,
                            forward,
                        } => {
                            let result = find_empty_result(&query);
                            let Some(wv) = content_views.get(&tab_id) else {
                                let _ = proxy_main.send_event(AppEvent::FindResult {
                                    tab_id,
                                    result,
                                });
                                return;
                            };
                            let js = find_page_script(&query, forward);
                            let proxy_find = proxy_main.clone();
                            let tab_id_cb = tab_id.clone();
                            let failed = run_in_page(wv, &js, false, move |result| {
                                let _ = proxy_find.send_event(AppEvent::FindResult {
                                    tab_id: tab_id_cb.clone(),
                                    result,
                                });
                            })
                            .is_err();
                            if failed {
                                let _ = proxy_main.send_event(AppEvent::FindResult {
                                    tab_id,
                                    result,
                                });
                            }
                        }
                        TabAction::SetZoom(level) => {
                            if let Some(id) = &state.tab_manager.active_tab_id {
                                if let Some(wv) = content_views.get(id) {
                                    let _ = wv.zoom(level);
                                }
                            }
                        }
                        TabAction::SetZoomFor { tab_id, level } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                let _ = wv.zoom(level);
                            }
                        }
                        TabAction::SetZoomAll(level) => {
                            for wv in content_views.values() {
                                let _ = wv.zoom(level);
                            }
                        }
                        TabAction::SetDefaultZoom(level) => {
                            for (id, wv) in &content_views {
                                if !state.zoom_levels.contains_key(id) {
                                    let _ = wv.zoom(level);
                                }
                            }
                        }
                        TabAction::ContentNavigate(url) => {
                            if let Some(id) = state.tab_manager.active_tab_id.clone() {
                                #[cfg(windows)]
                                {
                                    dismiss_tab_permissions(&id, &chrome);
                                    dismiss_tab_native_dialogs(
                                        &id,
                                        &chrome,
                                        url.starts_with("neura://"),
                                        true,
                                    );
                                }
                                close_gate.on_tab_navigated(&id, &state, &window, &chrome, &proxy_main);
                                if url.starts_with("neura://") {
                                    if pending_wake_build.as_ref().is_some_and(|(pid, _)| pid == &id) {
                                        pending_wake_build = None;
                                    }
                                    if let Some(mc) = media_controls.as_mut() {
                                        let req = mc.clear_tab(&id);
                                        spawn_smtc_artwork(&rt, &proxy_main, state.settings.privacy.https_only, req);
                                    }
                                    drop_content_view(&mut content_views, &id);
                                    state.clear_held_content_if(&id);
                                    apply_layout(
                                        &chrome,
                                        chrome_hwnd,
                                        &content_views,
                                        &state,
                                        &layout_config,
                                        &window,
                                    );
                                } else if let Some(wv) = content_views.get(&id) {
                                    wake_content_webview(wv);
                                    load_url_or_gate_ubol(
                                        &content_views,
                                        &id,
                                        &url,
                                        &state,
                                        &mut normal_ubol,
                                        &mut incognito_ubol,
                                        ubol_dir.as_deref(),
                                        &window,
                                        &proxy_main,
                                        &rt,
                                        &mut incognito_web_context,
                                        &shared_dl_dir,
                                        &browser_args,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                    );
                                } else {
                                    let is_incog = state.tab_manager.tab_is_incognito(&id);
                                    let ctx = if is_incog {
                                        incognito_web_context.as_mut().unwrap()
                                    } else {
                                        content_web_context.as_mut().unwrap()
                                    };
                                    match build_content_webview(
                                        &window,
                                        &id,
                                        &url,
                                        layout.content,
                                        proxy_main.clone(),
                                        ctx,
                                        is_incog,
                                        std::sync::Arc::clone(&shared_dl_dir),
                                        &state,
                                        &browser_args,
                                        false,
                                    ) {
                                        Ok(wv) => {
                                            #[cfg(windows)]
                                            let hwnd = webview_hwnd(&wv);
                                            restore_startup_cookies(
                                                &wv,
                                                is_incog,
                                                &startup_cookies,
                                                &mut cookies_restored,
                                            );
                                            content_views.insert(id.clone(), wv);
                                            finish_content_view_insert(
                                                &mut state,
                                                &chrome,
                                                &id,
                                                &mut pending_wake_build,
                                            );
                                            #[cfg(windows)]
                                            track_content_hwnd(hwnd, &id, &mut content_hwnds);
                                            apply_layout(
                                                &chrome,
                                                chrome_hwnd,
                                                &content_views,
                                                &state,
                                                &layout_config,
                                                &window,
                                            );
                                            load_url_or_gate_ubol(
                                                &content_views,
                                                &id,
                                                &url,
                                                &state,
                                                &mut normal_ubol,
                                                &mut incognito_ubol,
                                                ubol_dir.as_deref(),
                                                &window,
                                                &proxy_main,
                                                &rt,
                                                &mut incognito_web_context,
                                                &shared_dl_dir,
                                                &browser_args,
                                                &mut load_watches,
                                                &mut load_watch_next,
                                            );
                                        }
                                        Err(e) => tracing::error!(
                                            "create content view for navigation: {}",
                                            e
                                        ),
                                    }
                                }
                            }
                        }
                        TabAction::ExtendLoadWatch { tab_id, url } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                tracing::info!(
                                    target: "ventus::nav",
                                    tab = %tab_id,
                                    url = %crate::utils::url::log_url(&url),
                                    "ExtendLoadWatch: re-arming stall watchdog, keeping the live connection"
                                );
                                let active = state.tab_manager.active_tab_id.as_deref()
                                    == Some(tab_id.as_str());
                                if active {
                                    wake_content_webview(wv);
                                    set_content_bounds(wv, layout.content);
                                    let _ = wv.focus();
                                    #[cfg(windows)]
                                    if let Some(&hwnd) = content_hwnds.get(&tab_id) {
                                        bring_hwnd_to_top(hwnd);
                                        repaint_content_webview(hwnd);
                                    }
                                }
                                watch_load(
                                    &rt,
                                    &proxy_main,
                                    &mut load_watches,
                                    &mut load_watch_next,
                                    tab_id,
                                    url,
                                );
                            }
                        }
                        TabAction::NudgeContent { tab_id, url } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                let active = state.tab_manager.active_tab_id.as_deref()
                                    == Some(tab_id.as_str());
                                wake_content_webview(wv);
                                if active {
                                    let _ = wv.set_visible(false);
                                    let _ = wv.set_visible(true);
                                    set_content_bounds(wv, layout.content);
                                    let _ = wv.focus();
                                    #[cfg(windows)]
                                    if let Some(&hwnd) = content_hwnds.get(&tab_id) {
                                        repaint_content_webview(hwnd);
                                    }
                                }
                                watch_load(
                                    &rt,
                                    &proxy_main,
                                    &mut load_watches,
                                    &mut load_watch_next,
                                    tab_id,
                                    url,
                                );
                            }
                        }
                        TabAction::RetryAbortedNav {
                            retry_url,
                            tab_id,
                            nav_id,
                            delay_ms,
                        } => {
                            let proxy = proxy_main.clone();
                            rt.spawn(async move {
                                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                let _ = proxy.send_event(AppEvent::AbortedNavRetry { tab_id, nav_id, retry_url });
                            });
                        }
                        TabAction::ReloadContent { tab_id, url } => {
                            #[cfg(windows)]
                            dismiss_tab_native_dialogs(&tab_id, &chrome, false, true);
                            close_gate.on_tab_navigated(&tab_id, &state, &window, &chrome, &proxy_main);
                            if let Some(wv) = content_views.get(&tab_id) {
                                state.native_nav_ids.insert(tab_id.clone(), 0);
                                state.native_loads.remove(&tab_id);
                                state
                                    .pending_nav_urls
                                    .insert(tab_id.clone(), url.clone());
                                let active = state.tab_manager.active_tab_id.as_deref()
                                    == Some(tab_id.as_str());
                                if active {
                                    wake_content_webview(wv);
                                } else {
                                    resume_content_webview(wv);
                                }
                                let incognito = state.tab_manager.tab_is_incognito(&tab_id);
                                let gate = if incognito { &incognito_ubol } else { &normal_ubol };
                                // Never skip the ad blocker's startup hold for a reload.
                                let blocker_ready = !state.settings.privacy.ad_blocker_enabled
                                    || ubol_ready(gate, &ubol_sites(&state, incognito));
                                let reloaded = blocker_ready
                                    && user_reload.is_some_and(|bypass_cache| {
                                        reload_webview(wv, &url, bypass_cache)
                                    });
                                if reloaded {
                                    watch_load(
                                        &rt,
                                        &proxy_main,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                        tab_id.clone(),
                                        url.clone(),
                                    );
                                } else {
                                    load_url_or_gate_ubol(
                                        &content_views,
                                        &tab_id,
                                        &url,
                                        &state,
                                        &mut normal_ubol,
                                        &mut incognito_ubol,
                                        ubol_dir.as_deref(),
                                        &window,
                                        &proxy_main,
                                        &rt,
                                        &mut incognito_web_context,
                                        &shared_dl_dir,
                                        &browser_args,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                    );
                                }
                                apply_layout(
                                    &chrome,
                                    chrome_hwnd,
                                    &content_views,
                                    &state,
                                    &layout_config,
                                    &window,
                                );
                            } else {
                                let is_incog = state.tab_manager.tab_is_incognito(&tab_id);
                                let ctx = if is_incog {
                                    incognito_web_context.as_mut().unwrap()
                                } else {
                                    content_web_context.as_mut().unwrap()
                                };
                                match build_content_webview(
                                    &window,
                                    &tab_id,
                                    &url,
                                    layout.content,
                                    proxy_main.clone(),
                                    ctx,
                                    is_incog,
                                    std::sync::Arc::clone(&shared_dl_dir),
                                    &state,
                                    &browser_args,
                                    false,
                                ) {
                                    Ok(wv) => {
                                        #[cfg(windows)]
                                        let hwnd = webview_hwnd(&wv);
                                        restore_startup_cookies(
                                            &wv,
                                            is_incog,
                                            &startup_cookies,
                                            &mut cookies_restored,
                                        );
                                        content_views.insert(tab_id.clone(), wv);
                                        finish_content_view_insert(
                                            &mut state,
                                            &chrome,
                                            &tab_id,
                                            &mut pending_wake_build,
                                        );
                                        #[cfg(windows)]
                                        track_content_hwnd(hwnd, &tab_id, &mut content_hwnds);
                                        apply_layout(
                                            &chrome,
                                            chrome_hwnd,
                                            &content_views,
                                            &state,
                                            &layout_config,
                                            &window,
                                        );
                                        load_url_or_gate_ubol(
                                            &content_views,
                                            &tab_id,
                                            &url,
                                            &state,
                                            &mut normal_ubol,
                                            &mut incognito_ubol,
                                            ubol_dir.as_deref(),
                                            &window,
                                            &proxy_main,
                                            &rt,
                                            &mut incognito_web_context,
                                            &shared_dl_dir,
                                            &browser_args,
                                            &mut load_watches,
                                            &mut load_watch_next,
                                        );
                                    }
                                    Err(e) => tracing::error!("reload content view: {}", e),
                                }
                            }
                        }
                        TabAction::ActivateContent {
                            tab_id,
                            url,
                            loading,
                        } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                let restored = restored_tabs.contains(&tab_id);
                                let sleeping = state
                                    .tab_manager
                                    .get_tab(&tab_id)
                                    .map(|tab| tab.sleeping)
                                    .unwrap_or(false);
                                let is_loading = state
                                    .tab_manager
                                    .get_tab(&tab_id)
                                    .map(|tab| {
                                        tab.status == crate::browser::tab::TabStatus::Loading
                                    })
                                    .unwrap_or(loading);
                                let was_suspended = suspended_tabs.remove(&tab_id);
                                state.tab_manager.wake_tab(&tab_id);
                                if close_gate.has_active_prompt_for(&tab_id) {
                                    let _ = chrome.focus();
                                } else {
                                    let _ = wv.focus();
                                }
                                let _ = wv.zoom(tab_zoom(&state, &tab_id));
                                if was_suspended {
                                    wake_content_webview(wv);
                                    state.push_state_to_chrome(&chrome);
                                } else if sleeping && !restored {
                                    wake_content_webview(wv);
                                    state.push_state_to_chrome(&chrome);
                                } else if restored && !is_loading {
                                    state.load_recoveries.remove(&app::load_key(&tab_id, &url));
                                    begin_native_load(&mut state, &chrome, &tab_id);
                                    state.push_state_to_chrome(&chrome);
                                    wake_content_webview(wv);
                                    load_url_or_gate_ubol(
                                        &content_views,
                                        &tab_id,
                                        &url,
                                        &state,
                                        &mut normal_ubol,
                                        &mut incognito_ubol,
                                        ubol_dir.as_deref(),
                                        &window,
                                        &proxy_main,
                                        &rt,
                                        &mut incognito_web_context,
                                        &shared_dl_dir,
                                        &browser_args,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                    );
                                } else if is_loading {
                                    state.load_recoveries.remove(&app::load_key(&tab_id, &url));
                                    watch_load(
                                        &rt,
                                        &proxy_main,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                        tab_id.clone(),
                                        url.clone(),
                                    );
                                }
                                if !restored && !is_loading {
                                    if let Some(TabAction::ContentScriptOnTab { js, .. }) =
                                        app::translate_probe_action(&tab_id, &url, &state)
                                    {
                                        eval_page(wv, &js);
                                    }
                                }
                            } else {
                                // The tab has no WebView yet (restored/discarded). Building one is
                                // a ~400 ms synchronous, UI-thread-bound WebView2 operation, so
                                // doing it inline froze the UI on every such switch. Defer it:
                                // record the request and show the loading cover now (cheap), then
                                // let the coalescer in MainEventsCleared build only the tab that is
                                // still active once the switch burst settles — clicking through
                                // restored tabs no longer builds every tab you pass over.
                                state.set_content_cover(&chrome, true);
                                pending_wake_build = Some((tab_id.clone(), url.clone()));
                            }
                        }
                        TabAction::RebuildContent { tab_id, url } => {
                            close_gate.on_tab_navigated(&tab_id, &state, &window, &chrome, &proxy_main);
                            state.native_nav_ids.insert(tab_id.clone(), 0);
                            state.native_loads.remove(&tab_id);
                            state
                                .pending_nav_urls
                                .insert(tab_id.clone(), url.clone());
                            teardown_content_view(
                                &tab_id,
                                &chrome,
                                &mut content_views,
                                &mut content_hwnds,
                                &mut suspended_tabs,
                                &mut load_watches,
                                &mut state,
                                &mut media_controls,
                                &rt,
                                &proxy_main,
                            );
                            let is_incog = state.tab_manager.tab_is_incognito(&tab_id);
                            let ctx = if is_incog {
                                incognito_web_context.as_mut().unwrap()
                            } else {
                                content_web_context.as_mut().unwrap()
                            };
                            match build_content_webview(
                                &window,
                                &tab_id,
                                &url,
                                layout.content,
                                proxy_main.clone(),
                                ctx,
                                is_incog,
                                std::sync::Arc::clone(&shared_dl_dir),
                                &state,
                                &browser_args,
                                false,
                            ) {
                                Ok(wv) => {
                                    #[cfg(windows)]
                                    let hwnd = webview_hwnd(&wv);
                                    restore_startup_cookies(
                                        &wv,
                                        is_incog,
                                        &startup_cookies,
                                        &mut cookies_restored,
                                    );
                                    content_views.insert(tab_id.clone(), wv);
                                    finish_content_view_insert(
                                        &mut state,
                                        &chrome,
                                        &tab_id,
                                        &mut pending_wake_build,
                                    );
                                    #[cfg(windows)]
                                    track_content_hwnd(hwnd, &tab_id, &mut content_hwnds);
                                    apply_layout(
                                        &chrome,
                                        chrome_hwnd,
                                        &content_views,
                                        &state,
                                        &layout_config,
                                        &window,
                                    );
                                    load_url_or_gate_ubol(
                                        &content_views,
                                        &tab_id,
                                        &url,
                                        &state,
                                        &mut normal_ubol,
                                        &mut incognito_ubol,
                                        ubol_dir.as_deref(),
                                        &window,
                                        &proxy_main,
                                        &rt,
                                        &mut incognito_web_context,
                                        &shared_dl_dir,
                                        &browser_args,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                    );
                                }
                                Err(e) => tracing::error!("rebuild content view: {}", e),
                            }
                        }
                        TabAction::ApplyWebSecurity => {
                            // DoH / third-party-cookie blocking are baked into the WebView2
                            // environment's browser args, fixed when the environment is created.
                            // The chrome UI and every content tab now share ONE environment (a
                            // single browser process), so it can't be torn down and rebuilt in
                            // place. Relaunch Ventus: the fresh process recreates the shared
                            // environment with the new args and --restore-session reopens every
                            // tab. Session + cookies are snapshotted first, exactly like a normal
                            // exit, so nothing is lost.
                            if new_window {
                                // Secondary windows share the main instance's browser process;
                                // the env args only change when the whole app restarts.
                                let _ = chrome.evaluate_script(
                                    "window.__neura && window.__neura.showSuccess('Restart Ventus to apply privacy changes')",
                                );
                            } else {
                                save_window_size(&window, &mut state, custom_maximized);
                                save_session(&state);
                                push_cloud_sync(&state, &mut sync_dirty, sync_engine.as_ref(), !new_window);
                                save_open_cookies(&content_views, &state, &data_dir);
                                #[cfg(windows)]
                                {
                                    clear_pending_popups(false);
                                    clear_inflight_popups(false);
                                }
                                popups.clear();
                                close_secondary_windows(&data_dir);
                                // First, because the new process only waits a few seconds for this one.
                                finish_cloud_sync(&rt, sync_engine.take().map(cloud::engine::Engine::finish));
                                relaunch_self(true);
                                // Close chrome's controller so the shared msedgewebview2.exe can
                                // flush its cookie DB and exit, releasing the profile lock before
                                // the relaunched instance claims it.
                                close_chrome_controller(&chrome);
                                normal_ubol.close_pages();
                                incognito_ubol.close_pages();
                                #[cfg(windows)]
                                legacy_hosts.clear();
                                main_watchdog.shutdown();
                                shutdown_webview2(
                                    crash_sentinel.as_deref(),
                                    &[webview_data_dir.as_path(), incognito_data_dir.as_path()],
                                    &mut content_views,
                                    &mut content_hwnds,
                                    &mut app_panel_views,
                                    &mut content_web_context,
                                    &mut incognito_web_context,
                                );
                                wipe_incognito(&data_dir, &state);
                                clear_media_controls(&mut media_controls);
                                exit_now();
                            }
                        }
                        TabAction::DownloadControl { id, action } => {
                            #[cfg(windows)]
                            control_download(&id, action, &proxy_main);
                            #[cfg(not(windows))]
                            {
                                let _ = (&id, action);
                            }
                        }
                        TabAction::ClearCertificateDecisions => {
                            #[cfg(windows)]
                            clear_all_certificate_decisions(&chrome, &content_views, &app_panel_views, &popups, &state.trust);
                        }
                        TabAction::DownloadKeep { id, target, overwrite } => {
                            keep_download(id, target, overwrite, &proxy_main);
                        }
                        TabAction::DownloadCancelAll => {
                            #[cfg(windows)]
                            cancel_downloads(|incognito| state.lists_downloads(incognito));
                        }
                        TabAction::DownloadUpdate(download_url) => {
                            let proxy_dl = proxy_main.clone();
                            rt.spawn(async move {
                                let result =
                                    updater::download_update(&download_url, |received, total| {
                                        let _ =
                                            proxy_dl.send_event(AppEvent::UpdateDownloadProgress {
                                                received,
                                                total,
                                            });
                                    })
                                    .await;
                                match result {
                                    Ok(path) => {
                                        let _ = proxy_dl.send_event(AppEvent::UpdateDownloaded {
                                            path: path.to_string_lossy().to_string(),
                                        });
                                    }
                                    Err(e) => {
                                        let _ =
                                            proxy_dl.send_event(AppEvent::UpdateDownloadFailed {
                                                message: e.to_string(),
                                            });
                                    }
                                }
                            });
                        }
                        TabAction::ApplyUpdate(path) => {
                            if let Err(e) = updater::apply_update(std::path::Path::new(&path)) {
                                let m = serde_json::to_string(&e.to_string()).unwrap_or_default();
                                let _ = chrome.evaluate_script(&format!(
                                    "window.__neura && window.__neura.setUpdateState({{status:'error',error:{}}})",
                                    m
                                ));
                                return;
                            }
                            // The installer waits for this process, then swaps ventus.exe, which
                            // every open window locks: close them before this one exits.
                            close_secondary_windows(&data_dir);
                            if !new_window {
                                save_window_size(&window, &mut state, custom_maximized);
                                save_session(&state);
                            }
                            push_cloud_sync(&state, &mut sync_dirty, sync_engine.as_ref(), !new_window);
                            save_open_cookies(&content_views, &state, &data_dir);
                            #[cfg(windows)]
                            {
                                let _ = auth_window.take();
                                clear_pending_popups(false);
                                clear_inflight_popups(false);
                            }
                            popups.clear();
                            close_chrome_controller(&chrome);
                            normal_ubol.close_pages();
                            incognito_ubol.close_pages();
                            #[cfg(windows)]
                            legacy_hosts.clear();
                            main_watchdog.shutdown();
                            shutdown_webview2(
                                crash_sentinel.as_deref(),
                                &[webview_data_dir.as_path(), incognito_data_dir.as_path()],
                                &mut content_views,
                                &mut content_hwnds,
                                &mut app_panel_views,
                                &mut content_web_context,
                                &mut incognito_web_context,
                            );
                            wipe_incognito(&data_dir, &state);
                            clear_media_controls(&mut media_controls);
                            finish_cloud_sync(&rt, sync_engine.take().map(cloud::engine::Engine::finish));
                            exit_now();
                        }
                        TabAction::MediaButtonHover { tab_id, token, active } => {
                            if let Some(wv) = content_views.get(&tab_id) {
                                if let Some(key) = MEDIA_IPC_KEYS.with(|m| m.borrow().get(&tab_id).cloned()) {
                                    eval_page(wv, &media_command(&key, serde_json::json!([token,active])));
                                }
                            }
                        }
                        TabAction::DownloadMedia { tab_id, token, action } => {
                            let page = state.tab_manager.active_tab().map(|tab| tab.url.clone()).unwrap_or_default();
                            let stem = media_stem(&page);
                            let dispatched = content_views.get(&tab_id).and_then(|wv| {
                                let key = MEDIA_IPC_KEYS.with(|m| m.borrow().get(&tab_id).cloned())?;
                                if token & browser::media_registry::NETWORK != 0 {
                                    let (url,stream) = MEDIA_ASSETS.with(|m| m.borrow().get(&tab_id)?.resolve(token))?;
                                    return proxy_main.send_event(AppEvent::MediaSource {
                                        tab_id:tab_id.clone(),page:page.clone(),url,token,action,stream,stem,browser:false,
                                    }).ok();
                                }
                                let js = media_command(&key,serde_json::json!([token,action,stem]));
                                let proxy = proxy_main.clone();
                                let tab_id = tab_id.clone();
                                let page = page.clone();
                                run_in_page(wv, &js, false, move |result| {
                                    if action == MediaAction::List {
                                        let _ = proxy.send_event(AppEvent::MediaChoices {
                                            tab_id: tab_id.clone(), page: page.clone(), token,
                                            choices: MEDIA_ASSETS.with(|m| m.borrow_mut().entry(tab_id.clone()).or_default().catalog(&result)),
                                        });
                                        return;
                                    }
                                    let value = (result.len() <= 32768).then(|| serde_json::from_str::<serde_json::Value>(&result).ok()).flatten().unwrap_or_default();
                                    let direct = value["browser"].as_str().or_else(|| value.as_str());
                                    let observed = MEDIA_ASSETS.with(|m| {
                                        m.borrow().get(&tab_id).map_or(Ok(None), |r| r.manifest(&value["resources"], direct))
                                    });
                                    // A single visible player on a declared video page may request
                                    // separate master, video and audio playlists. Resolve its page
                                    // instead of offering unrelated assets or guessing a variant.
                                    let watch_page = value["watch"] == true && value["stream"].is_string();
                                    if value["error"] == "multiple_streams" || (observed.is_err() && !watch_page) {
                                        let _ = proxy.send_event(AppEvent::MediaChoices {
                                            tab_id: tab_id.clone(), page: page.clone(), token,
                                            choices: serde_json::json!({"chooseMedia":true}),
                                        });
                                        return;
                                    }
                                    let observed = observed.unwrap_or_default();
                                    let stream = observed.as_deref().or_else(|| value["stream"].as_str());
                                    let native = value["browser"].as_str().filter(|_| stream.is_none());
                                    let Some(url) = native.or(stream).or_else(|| value.as_str()).filter(|url| !url.is_empty()) else {
                                        // A missing selection isn't a URL policy rejection. Never display
                                        // arbitrary error text returned by a page in the browser UI.
                                        let message = if value["error"] == "missing_permalink" {
                                            "Ventus couldn't find a link to this post. Open the post and try again."
                                        } else {
                                            "The player changed or is unavailable. Try again."
                                        };
                                        let event = if action == MediaAction::Qualities {
                                            AppEvent::MediaChoices {
                                                tab_id: tab_id.clone(), page: page.clone(), token, choices: serde_json::json!(message),
                                            }
                                        } else {
                                            AppEvent::MediaStopped(token, Some(message))
                                        };
                                        let _ = proxy.send_event(event);
                                        return;
                                    };
                                    let renewed = native.is_none().then(|| MEDIA_ASSETS.with(|m| m.borrow().get(&tab_id)?.refreshed(url))).flatten();
                                    let url = renewed.unwrap_or_else(|| url.to_owned());
                                    let _ = proxy.send_event(AppEvent::MediaSource {
                                        tab_id: tab_id.clone(), page: page.clone(), url, token, action, stream: stream.is_some(), stem: stem.clone(), browser: native.is_some(),
                                    });
                                }).ok()
                            });
                            if dispatched.is_none() {
                                let message = "This media is no longer available.";
                                let event = if matches!(action, MediaAction::List | MediaAction::Qualities) {
                                    AppEvent::MediaChoices { tab_id, page, token, choices: serde_json::json!(message) }
                                } else {
                                    AppEvent::MediaStopped(token, Some(message))
                                };
                                let _ = proxy_main.send_event(event);
                            }
                        }
                        TabAction::SaveImageAs { url } => {
                            let active_tab = state.tab_manager.active_tab_id.as_deref();
                            let from_subframe =
                                context_menu_subframe_tab.take().as_deref() == active_tab
                                    && active_tab.is_some();
                            let native_handled = active_tab.is_some_and(|tab_id| {
                                try_native_context_menu_cmd(tab_id, NativeContextCmd::SaveImage)
                            });
                            if !native_handled && !from_subframe {
                                let filename = image_filename_from_url(&url);
                                let mut dlg = rfd::FileDialog::new()
                                    .set_title("Save image as")
                                    .set_file_name(&filename)
                                    .add_filter(
                                        "Images",
                                        &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif"],
                                    )
                                    .add_filter("All files", &["*"]);
                                // Default to the configured download folder, else the user's Downloads.
                                let default_dir = {
                                    let prefs = shared_dl_dir
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .clone();
                                    if prefs.dir.exists() {
                                        Some(prefs.dir)
                                    } else {
                                        directories::UserDirs::new()
                                            .and_then(|ud| ud.download_dir().map(|p| p.to_path_buf()))
                                    }
                                };
                                if let Some(dir) = default_dir {
                                    dlg = dlg.set_directory(dir);
                                }
                                if let Some(dest) = {
                                    let _wd_pause = pause_watchdog();
                                    dlg.save_file()
                                } {
                                    let dest_str = dest.to_string_lossy().to_string();
                                    let fname = dest
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or(&filename)
                                        .to_string();
                                    // Show the download immediately (panel + feedback animation).
                                    let _ = proxy_main.send_event(AppEvent::DownloadStarted {
                                        id: None,
                                        url: url.clone(),
                                        filename: fname,
                                        path: dest_str.clone(),
                                        total: None,
                                        incognito: state.active_is_incognito(),
                                    });
                                    if url.starts_with("data:") {
                                        // Self-contained — decode and write without involving the page.
                                        let proxy_sa = proxy_main.clone();
                                        rt.spawn(async move {
                                            let ok = decode_data_url(&url)
                                                .and_then(|bytes| Ok(std::fs::write(&dest, bytes)?))
                                                .is_ok();
                                            let _ = proxy_sa.send_event(AppEvent::DownloadCompleted {
                                                url,
                                                path: Some(dest_str),
                                                success: ok,
                                            });
                                        });
                                    } else {
                                        // Fetch inside the active page (cookies, session, blob: access),
                                        // then write the bytes it returns. SaveImageData resolves it.
                                        let active = state.tab_manager.active_tab_id.clone();
                                        let referer = state
                                            .tab_manager
                                            .active_tab()
                                            .map(|t| t.url.clone())
                                            .unwrap_or_default();
                                        let live = active
                                            .as_ref()
                                            .and_then(|id| content_views.get(id))
                                            .is_some();
                                        if live {
                                            let save_id = uuid::Uuid::new_v4().to_string();
                                            let script = save_image_fetch_script(&save_id, &url);
                                            if let Some(wv) =
                                                active.as_ref().and_then(|id| content_views.get(id))
                                            {
                                                eval_page(wv, &script);
                                                pending_image_saves.insert(
                                                    save_id,
                                                    PendingImageSave {
                                                        dest,
                                                        url,
                                                        referer,
                                                    },
                                                );
                                            }
                                        } else {
                                            // No live page (e.g. internal tab) — best-effort server fetch.
                                            let proxy_sa = proxy_main.clone();
                                            rt.spawn(async move {
                                                let ok = match fetch_image_bytes(&url, &referer).await {
                                                    Ok(bytes) => std::fs::write(&dest, bytes).is_ok(),
                                                    Err(_) => false,
                                                };
                                                let _ = proxy_sa.send_event(AppEvent::DownloadCompleted {
                                                    url,
                                                    path: Some(dest_str),
                                                    success: ok,
                                                });
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        TabAction::CopyImageToClipboard { url } => {
                            let active_tab = state.tab_manager.active_tab_id.as_deref();
                            let from_subframe =
                                context_menu_subframe_tab.take().as_deref() == active_tab
                                    && active_tab.is_some();
                            let seq_before = clipboard_sequence_number();
                            let native_handled = active_tab.is_some_and(|tab_id| {
                                try_native_context_menu_cmd(tab_id, NativeContextCmd::CopyImage)
                            });
                            if native_handled {
                                // Chromium performs `copyImage` asynchronously; wait briefly for
                                // Windows' clipboard sequence number to advance before reporting.
                                let proxy_cp = proxy_main.clone();
                                rt.spawn(async move {
                                    for _ in 0..40 {
                                        if clipboard_sequence_number() != seq_before {
                                            let _ = proxy_cp
                                                .send_event(AppEvent::CopyImageResult { success: true });
                                            return;
                                        }
                                        tokio::time::sleep(Duration::from_millis(50)).await;
                                    }
                                });
                            } else if from_subframe {
                                let _ = proxy_main
                                    .send_event(AppEvent::CopyImageResult { success: false });
                            } else if url.starts_with("data:") {
                                let proxy_cp = proxy_main.clone();
                                rt.spawn(async move {
                                    let ok = decode_data_url(&url)
                                        .and_then(|b| write_image_to_clipboard(&b, clipboard_owner))
                                        .is_ok();
                                    let _ = proxy_cp
                                        .send_event(AppEvent::CopyImageResult { success: ok });
                                });
                            } else if let Some((id, wv)) = state
                                .tab_manager
                                .active_tab_id
                                .as_ref()
                                .and_then(|id| content_views.get(id).map(|wv| (id, wv)))
                            {
                                copy_image_pending = Some((id.clone(), url.clone()));
                                eval_page(wv, &copy_image_fetch_script(&url));
                            } else {
                                let referer = state
                                    .tab_manager
                                    .active_tab()
                                    .map(|t| t.url.clone())
                                    .unwrap_or_default();
                                let proxy_cp = proxy_main.clone();
                                rt.spawn(async move {
                                    let ok = match fetch_image_bytes(&url, &referer).await {
                                        Ok(b) => write_image_to_clipboard(&b, clipboard_owner).is_ok(),
                                        Err(_) => false,
                                    };
                                    let _ = proxy_cp
                                        .send_event(AppEvent::CopyImageResult { success: ok });
                                });
                            }
                        }
                        TabAction::SetFullscreen(active) => {
                            set_window_corners(&window, !active);
                            if active {
                                let glass_active = set_window_surface(
                                    &window,
                                    webview_theme(&state.settings.appearance.theme),
                                    state.settings.appearance.transparent_glass,
                                    true,
                                );
                                if state.glass_active != glass_active {
                                    state.glass_active = glass_active;
                                    state.push_state_to_chrome(&chrome);
                                }
                            }
                            let _ = chrome.evaluate_script(&format!(
                                "window.__neura && window.__neura.setContentFullscreen({})",
                                active
                            ));
                            if active {
                                let was_maximized = custom_maximized || window.is_maximized();
                                if fullscreen_restore_maximized.is_none() {
                                    fullscreen_restore_maximized = Some(was_maximized);
                                }
                                if was_maximized {
                                    window.set_maximized(false);
                                    restore_window(&window);
                                    custom_maximized = false;
                                    keep_frameless(&window);
                                }
                                fullscreen_msg.store(true, Ordering::SeqCst);
                                window.set_fullscreen(Some(Fullscreen::Borderless(
                                    window.current_monitor(),
                                )));
                                set_fullscreen_z(&window, true);
                            } else {
                                fullscreen_msg.store(false, Ordering::SeqCst);
                                let should_restore_maximized =
                                    fullscreen_restore_maximized.take().unwrap_or(false);
                                window.set_fullscreen(None);
                                set_fullscreen_z(&window, false);
                                let glass_active = set_window_surface(
                                    &window,
                                    webview_theme(&state.settings.appearance.theme),
                                    state.settings.appearance.transparent_glass,
                                    false,
                                );
                                if state.glass_active != glass_active {
                                    state.glass_active = glass_active;
                                    state.push_state_to_chrome(&chrome);
                                }
                                restore_maximized_after_fullscreen = should_restore_maximized;
                            }
                            apply_layout(
                                &chrome,
                                chrome_hwnd,
                                &content_views,
                                &state,
                                &layout_config,
                                &window,
                            );
                            sync_fullscreen_layout = true;
                            window.request_redraw();
                        }
                        TabAction::AppPanelSelect { url } => {
                            if !app_panel_views.contains_key(&url) {
                                let panel_id = app_panel_id(&url);
                                let rect = layout.app_panel_body.unwrap_or(layout.content);
                                // Same rule as tabs: nothing reaches the network before uBOL is ready.
                                let sites = ubol_sites(&state, false);
                                let hold = state.settings.privacy.ad_blocker_enabled
                                    && is_web_url(&url)
                                    && !normal_ubol.failed
                                    && !ubol_ready(&normal_ubol, &sites)
                                    && ubol_dir.is_some();
                                if hold && !normal_ubol.running {
                                    if let Some(dir) = ubol_dir.as_deref() {
                                        start_ubol_sync(&mut normal_ubol, false, sites, &chrome, None, dir, &proxy_main, &rt);
                                    }
                                }
                                let ctx = content_web_context.as_mut().unwrap();
                                match build_content_webview(
                                    &window,
                                    &panel_id,
                                    &url,
                                    rect,
                                    proxy_main.clone(),
                                    ctx,
                                    false,
                                    std::sync::Arc::clone(&shared_dl_dir),
                                    &state,
                                    &browser_args,
                                    !hold,
                                ) {
                                    Ok(wv) => {
                                        if hold {
                                            held_app_panels.insert(url.clone());
                                        } else {
                                            held_app_panels.remove(&url);
                                        }
                                        app_panel_views.insert(url.clone(), wv);
                                    }
                                    Err(e) => tracing::error!("create app panel view: {}", e),
                                }
                            }
                            sync_app_panel_views(
                                &app_panel_views,
                                &mut app_panel_suspended,
                                &state,
                                &window,
                                &layout_config,
                            );
                            if let Some(wv) = app_panel_views.get(&url) {
                                wake_content_webview(wv);
                            }
                        }
                        TabAction::NavigateAppPanel { panel, url } => {
                            if let Some(view) = app_panel_views.get(&panel) {
                                if let Err(error) = navigate_content_webview(view, &url) {
                                    tracing::warn!(target: "ventus::nav", %error, "app panel upgrade failed");
                                }
                            }
                        }
                        TabAction::AppPanelReload => {
                            if let Some(url) = state.app_panel_active.as_ref() {
                                #[cfg(windows)]
                                dismiss_tab_native_dialogs(&app_panel_id(url), &chrome, false, true);
                                if let Some(wv) = app_panel_views.get(url) {
                                    eval_page(wv, "location.reload()");
                                }
                            }
                        }
                        TabAction::AppPanelCloseView => {
                            sync_app_panel_views(
                                &app_panel_views,
                                &mut app_panel_suspended,
                                &state,
                                &window,
                                &layout_config,
                            );
                            reconcile_media_controls(
                                &mut media_controls,
                                &content_views,
                                &suspended_tabs,
                                &app_panel_views,
                                &app_panel_suspended,
                                &rt,
                                &proxy_main,
                                state.settings.privacy.https_only,
                            );
                        }
                    }
                    // A private session ends with its last page. The hidden uBOL pages must not
                    // outlive it, or cookies and logins carry over to the next private tab.
                    if (incognito_ubol.counter.is_some() || (incognito_ubol.failed && incognito_ubol.probe.is_some()))
                        && !content_views.keys().any(|id| state.tab_manager.tab_is_incognito(id))
                    {
                        incognito_ubol.close_pages();
                    }
                    let current_active = state.tab_manager.active_tab_id.clone();
                    if current_active != last_active_tab_id {
                        #[cfg(windows)]
                        sync_content_z_order(&content_views, chrome_hwnd, &state, true);
                        if let Some(ref id) = current_active {
                            if let Some(wv) = content_views.get(id) {
                                if !chrome_owns_content(&state) {
                                    let was_suspended = suspended_tabs.remove(id);
                                    let was_sleeping = state
                                        .tab_manager
                                        .get_tab(id)
                                        .map(|tab| tab.sleeping)
                                        .unwrap_or(false);
                                    if was_suspended || was_sleeping {
                                        state.tab_manager.wake_tab(id);
                                        wake_content_webview(wv);
                                        state.push_state_to_chrome(&chrome);
                                    } else {
                                        set_content_visible_cached(wv, true);
                                    }
                                    let _ = wv.focus();
                                }
                            }
                            if let Some(tab) = state.tab_manager.get_tab(id) {
                                let url = tab.url.clone();
                                let is_neura = tab.is_neura_page();
                                let loading =
                                    tab.status == crate::browser::tab::TabStatus::Loading;
                                let already_queued = pending_wake_build
                                    .as_ref()
                                    .map(|(pid, _)| pid.as_str() == id.as_str())
                                    .unwrap_or(false);
                                let missing = tab_needs_content(tab, content_views.contains_key(id));
                                if missing && !already_queued {
                                    state.set_content_cover(&chrome, true);
                                    pending_wake_build = Some((id.clone(), url));
                                } else if loading && !url.trim().is_empty() && !is_neura {
                                    state.load_recoveries.remove(&app::load_key(id, &url));
                                    watch_load(
                                        &rt,
                                        &proxy_main,
                                        &mut load_watches,
                                        &mut load_watch_next,
                                        id.clone(),
                                        url,
                                    );
                                }
                            }
                            #[cfg(windows)]
                            if let Some(&hwnd) = content_hwnds.get(id) {
                                repaint_content_webview(hwnd);
                            }
                        }
                        last_active_tab_id = current_active;
                    }
                } else {
                    if cover_cleared {
                        apply_layout(
                            &chrome,
                            chrome_hwnd,
                            &content_views,
                            &state,
                            &layout_config,
                            &window,
                        );
                    }
                }
                sync_active_ubol(
                    &content_views,
                    &state,
                    ubol_dir.as_deref(),
                    &mut normal_ubol,
                    &mut incognito_ubol,
                    &proxy_main,
                    &rt,
                );
            }

            Event::MainEventsCleared => {
                // Mirror Chromium's AutoPictureInPictureTabHelper: close auto-PiP when returning
                // to its opener tab, and trigger `enterpictureinpicture` when switching away from
                // an eligible active tab (e.g. Google Meet).
                let curr_active_tab = state.tab_manager.active_tab_id.clone();
                if curr_active_tab != auto_pip_active_tab {
                    auto_pip_generation = auto_pip_generation.wrapping_add(1);
                    auto_pip_prompt = None;
                    let prev_active_tab =
                        std::mem::replace(&mut auto_pip_active_tab, curr_active_tab.clone());
                    if let Some(ref curr) = curr_active_tab {
                        for (&id, p) in &mut popups {
                            if p.closing || !p.opener_tab_id().is_some_and(|op|
                                auto_pip_returned(p.is_auto_entered(), op, Some(curr)))
                            {
                                continue;
                            }
                            p.request_pip_close(id, &proxy_main, &rt, true);
                        }
                        if let Some(wv) = content_views.get(curr) {
                            eval_page(wv, "window.__neuraAutoPipExit?.()");
                        }
                    }
                    if let Some(ref prev) = prev_active_tab {
                        let has_existing_pip = popups.values().any(PopupWindow::is_pip);
                        if !state.minimized
                            && !has_existing_pip
                            && state.tab_manager.get_tab(prev).is_some()
                        {
                            if let Some(wv) = content_views.get(prev) {
                                #[cfg(windows)]
                                check_auto_pip(wv, prev.clone(), auto_pip_generation, proxy_main.clone());
                            }
                        }
                    }
                }
                #[cfg(windows)]
                // Extra windows are separate processes, so only the main one serves the pipe.
                outside.sync(!new_window && state.settings.ai.allow_outside_control, &state.settings.ai.outside);
                #[cfg(windows)]
                legacy::sync(&mut legacy_hosts, &state, &window, &layout_config, &proxy_main);
                // Persist navigation and explicit tab/workspace changes once per event batch.
                if std::mem::take(&mut save_session_after_batch) {
                    pending_session_save = None;
                    save_session(&state);
                }
                #[cfg(windows)]
                {
                    let stale = native_inspector::stale_tabs(&state, &content_hwnds, chrome_hwnd);
                    if !stale.is_empty() {
                        for tab_id in stale {
                            native_inspector::close(&tab_id);
                            state.devtools_tabs.remove(&tab_id);
                        }
                        apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
                    }
                }
                // Build at most one deferred wake-tab per drained event batch, and only if it is
                // still the active tab. Rapid tab switching enqueues several requests; they all
                // overwrite `pending_wake_build`, so here we pay the ~400 ms WebView2 build once,
                // for the tab the user actually landed on, instead of once per tab skipped over.
                if let Some((wake_id, wake_url)) = pending_wake_build.take() {
                    let still_active =
                        state.tab_manager.active_tab_id.as_deref() == Some(wake_id.as_str());
                    let needs_content = state
                        .tab_manager
                        .get_tab(&wake_id)
                        .is_some_and(|tab| tab_needs_content(tab, content_views.contains_key(&wake_id)));
                    if still_active && needs_content {
                        build_woken_content_tab(
                            &wake_id,
                            &wake_url,
                            &window,
                            &chrome,
                            chrome_hwnd,
                            &layout_config,
                            &proxy_main,
                            &rt,
                            &mut state,
                            &mut content_views,
                            &mut content_hwnds,
                            &mut content_web_context,
                            &mut incognito_web_context,
                            &shared_dl_dir,
                            &browser_args,
                            ubol_dir.as_deref(),
                            &mut normal_ubol,
                            &mut incognito_ubol,
                            &startup_cookies,
                            &mut cookies_restored,
                            &mut load_watches,
                            &mut load_watch_next,
                        );
                        // WebView2 controller creation pumps Win32 messages inside
                        // MainEventsCleared, which can leave arriving UserEvents in tao's
                        // internal event_buffer once we return to ControlFlow::Wait.
                        // Posting a no-op UserEvent wakes tao immediately so it drains them.
                        let _ = proxy_main.send_event(AppEvent::WakeFlush);
                    }
                }
                if clear_stale_cover(&mut state, &chrome, pending_wake_build.as_ref()) {
                    apply_layout(
                        &chrome,
                        chrome_hwnd,
                        &content_views,
                        &state,
                        &layout_config,
                        &window,
                    );
                }
                if state.content_cover_open != cover_was_open {
                    #[cfg(windows)]
                    {
                        let layout = AppLayout::calculate(
                            layout_size(&window, &state),
                            window.scale_factor(),
                            &state,
                            &layout_config,
                        );
                        sync_content_clip(&content_views, &state, layout);
                        if !state.content_cover_open {
                            nudge_active_content(&content_views, &content_hwnds, &state, layout);
                        }
                    }
                    if state.content_cover_open {
                        arm_cover_watch(&rt, &proxy_main, &mut cover_watch_id);
                    }
                }
                cover_was_open = state.content_cover_open;
                SIDEBAR_AUTO_HIDE_PEEKING.store(
                    state.sidebar_auto_hide_open && !state.sidebar_pinned,
                    Ordering::Relaxed,
                );
                let ew_size = layout_size(&window, &state);
                let ew_scale = window.scale_factor().to_bits();
                let ew_rows = ui::chrome::ChromeRows::for_state(&state).total();
                let ew_key = (
                    (ew_size.width, ew_size.height),
                    ew_scale,
                    ew_rows,
                    matches!(state.settings.appearance.tab_layout, config::TabLayout::Horizontal),
                    state.top_bar_auto_hides(),
                    matches!(state.settings.appearance.sidebar_mode, config::SidebarMode::AutoHide),
                    state.sidebar_auto_hide_open,
                    state.sidebar_pinned,
                    state.content_fullscreen,
                    state.minimized,
                );
                if last_edge_watch_key != Some(ew_key) {
                    last_edge_watch_key = Some(ew_key);
                    sync_edge_watch(
                        &edge_watch,
                        &state,
                        AppLayout::calculate(
                            ew_size,
                            window.scale_factor(),
                            &state,
                            &layout_config,
                        ),
                    );
                }

                let code = shortcut_msg.swap(SC_NONE, Ordering::SeqCst);
                if code != SC_NONE {
                    run_shortcut(code, &proxy_main, &state);
                }
                if f11_msg.swap(false, Ordering::SeqCst) {
                    let _ =
                        proxy_main.send_event(AppEvent::Chrome(ChromeCommand::ToggleFullscreen));
                }
                if restore_maximized_after_fullscreen {
                    set_window_maximized(&window, true, &mut custom_maximized);
                    sync_window_maximized(&chrome, custom_maximized);
                    restore_maximized_after_fullscreen = false;
                }
                if sync_fullscreen_layout {
                    apply_layout(
                        &chrome,
                        chrome_hwnd,
                        &content_views,
                        &state,
                        &layout_config,
                        &window,
                    );
                    sync_fullscreen_layout = false;
                }
                if Instant::now() >= heal_content_at {
                    heal_content_at = Instant::now() + HEAL_CONTENT_EVERY;
                    #[cfg(windows)]
                    {
                        let layout = AppLayout::calculate(
                            layout_size(&window, &state),
                            window.scale_factor(),
                            &state,
                            &layout_config,
                        );
                        let sig = (
                            state.tab_manager.active_tab_id.clone(),
                            (
                                layout.content.x,
                                layout.content.y,
                                layout.content.width,
                                layout.content.height,
                            ),
                            chrome_needs_top(&state),
                        );
                        if heal_last_sig.as_ref() != Some(&sig) {
                            heal_last_sig = Some(sig);
                            heal_repeats_left = HEAL_SETTLE_REPEATS;
                        }
                        if heal_repeats_left > 0 {
                            heal_repeats_left -= 1;
                            heal_active_content(&content_views, &content_hwnds, &state, layout);
                        }
                    }
                }
                if Instant::now() >= sleep_check_at {
                    let free_mb = available_memory_mb();
                    let commit_mb = available_commit_mb();
                    let critical = commit_mb <= CRITICAL_COMMIT_MB;
                    let next_check = if critical {
                        TAB_SLEEP_CHECK_CRITICAL
                    } else if free_mb <= 1024 {
                        TAB_SLEEP_CHECK_FAST
                    } else {
                        TAB_SLEEP_CHECK_EVERY
                    };
                    sleep_check_at = Instant::now() + next_check;
                    let trim = trim_tab_memory(
                        &chrome,
                        &mut content_views,
                        &mut content_hwnds,
                        &mut suspended_tabs,
                        &mut load_watches,
                        &mut state,
                        free_mb,
                        commit_mb,
                        true,
                    );
                    if trim.critical && trim.discarded > 0 {
                        tracing::warn!(
                            target: "ventus::perf",
                            commit_mb,
                            free_mb,
                            discarded = trim.discarded,
                            live = content_views.len(),
                            max_live = trim.max_live,
                            "commit memory critical - shed background tabs to head off a WebView2 OOM crash"
                        );
                    }
                    if trim.changed {
                        reconcile_media_controls(
                            &mut media_controls,
                            &content_views,
                            &suspended_tabs,
                            &app_panel_views,
                            &app_panel_suspended,
                            &rt,
                            &proxy_main,
                            state.settings.privacy.https_only,
                        );
                        state.push_state_to_chrome(&chrome);
                        apply_layout(
                            &chrome,
                            chrome_hwnd,
                            &content_views,
                            &state,
                            &layout_config,
                            &window,
                        );
                    }
                }
                // Periodic proactive cookie snapshot.  Complements per-navigation saves
                // so cookies written by background JS (e.g. Google token refresh) are
                // also captured even if no new page navigation occurs.
                if Instant::now() >= cookie_save_at {
                    cookie_save_at = Instant::now() + COOKIE_SAVE_EVERY;
                    let active_id = state.tab_manager.active_tab_id.clone();
                    if let Some(id) = active_id {
                        if !state.tab_manager.tab_is_incognito(&id) {
                            if let Some(wv) = content_views.get(&id) {
                                last_cookie_snap_at = Some(Instant::now());
                                browser::cookie_manager::trigger_save(wv, cookie_tx.clone());
                            }
                        }
                    }
                }
                if state.settings.privacy.auto_crash_report
                    && cloud::config::is_configured()
                    && Instant::now() >= error_report_at
                {
                    if let Some(kind) = utils::log_buffer::take_auto_pending() {
                        error_report_at = Instant::now() + ERROR_REPORT_COOLDOWN;
                        let (kind, msg) = match kind {
                            utils::log_buffer::AutoLogKind::Error => {
                                ("error", "Automatic error report")
                            }
                            utils::log_buffer::AutoLogKind::Warning => {
                                ("warning", "Automatic warning report")
                            }
                        };
                        let report = app::build_report(&state, kind, msg.into(), String::new());
                        rt.spawn(async move {
                            match cloud::report::send(report).await {
                                Ok(()) => tracing::info!(target: "ventus::report", "automatic report uploaded"),
                                Err(e) => tracing::warn!(target: "ventus::report", error = %e, "automatic report upload failed"),
                            }
                        });
                    }
                }
                // A handler blocked the UI long enough to count as a real freeze: report it
                // (cooldown-gated) with the offending event + duration. The ride-along logs make
                // the cause identifiable after the fact.
                if state.settings.privacy.auto_crash_report
                    && cloud::config::is_configured()
                    && Instant::now() >= freeze_report_at
                {
                    let frozen = WORST_FREEZE.lock().ok().and_then(|mut g| g.take());
                    if let Some((ms, label)) = frozen {
                        freeze_report_at = Instant::now() + FREEZE_REPORT_COOLDOWN;
                        let msg = format!(
                            "Main-thread freeze: '{}' blocked the UI for {} ms",
                            label, ms
                        );
                        let report = app::build_report(&state, "freeze", msg, String::new());
                        rt.spawn(async move {
                            let _ = cloud::report::send(report).await;
                        });
                    }
                }
            }

            // All events for a wrapped popup window are handled here so they never reach the
            // main-window arms below (a popup close must not exit the app).
            Event::WindowEvent { window_id, event, .. }
                if auto_pip_prompt.as_ref().is_some_and(|p| p.window.id() == window_id) => {
                if matches!(event, WindowEvent::CloseRequested) {
                    auto_pip_prompt = None;
                }
            }

            #[cfg(windows)]
            Event::WindowEvent { window_id, .. }
                if INFLIGHT_POPUPS.with(|m| m.borrow().values().any(|p| p.window.id() == window_id)) => {}

            Event::WindowEvent {
                window_id, event, ..
            } if popups.values().any(|p| p.window.id() == window_id) => {
                match event {
                    WindowEvent::CloseRequested => {
                        if let Some(id) = popups
                            .iter()
                            .find(|(_, p)| p.window.id() == window_id)
                            .map(|(id, _)| *id)
                        {
                            let _ = proxy_main.send_event(AppEvent::PopupDismiss { id });
                        }
                    }
                    WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                        if let Some(p) = popups.values().find(|p| p.window.id() == window_id) {
                            layout_popup(p);
                        }
                    }
                    _ => {}
                }
            }

            #[cfg(windows)]
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } if auth_window.as_ref().map(|(w, _)| w.id()) == Some(window_id) => {
                auth_window = None;
                let _ = chrome.evaluate_script(
                    "window.__neura && window.__neura.authIdle && window.__neura.authIdle()",
                );
            }

            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event,
                        is_synthetic: false,
                        ..
                    },
                ..
            } if key_pressed(&event, KeyCode::F11) => {
                let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::ToggleFullscreen));
            }

            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event,
                        is_synthetic: false,
                        ..
                    },
                ..
            } if key_pressed(&event, KeyCode::F12) => {
                let _ = proxy_main.send_event(AppEvent::Chrome(ChromeCommand::OpenDevtools));
            }

            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event,
                        is_synthetic: false,
                        ..
                    },
                ..
            } if state.content_fullscreen && key_pressed(&event, KeyCode::Escape) => {
                let _ = proxy_main.send_event(AppEvent::Chrome(
                    ChromeCommand::ContentFullscreenChange { active: false },
                ));
            }

            Event::WindowEvent {
                event: WindowEvent::Moved(_),
                ..
            } => {
                #[cfg(windows)]
                sync_popup_shadow_position(window.hwnd() as isize);
            }

            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if size.width == 0 || size.height == 0 || window.is_minimized() {
                    #[cfg(windows)]
                    hide_popup_shadow();
                    if !state.minimized {
                        state.minimized = true;
                        state.clear_held_content();
                        let low_mem = state.settings.performance.memory_saver_enabled;
                        suspend_all_for_minimize(
                            &chrome,
                            &content_views,
                            &app_panel_views,
                            &state,
                        );
                        if low_mem {
                            trim_working_set();
                        }
                    }
                    return;
                }
                let restored_from_minimize = state.minimized;
                if state.minimized {
                    state.minimized = false;
                    let _ = chrome.set_visible(true);
                    for (views, suspended) in [
                        (&content_views, &suspended_tabs),
                        (&app_panel_views, &app_panel_suspended),
                    ] {
                        for (k, wv) in views {
                            if !suspended.contains(k) {
                                set_content_memory_normal(wv);
                            }
                        }
                    }
                }
                let is_maximized = window.is_maximized();
                if is_maximized != custom_maximized {
                    custom_maximized = is_maximized;
                    sync_window_maximized(&chrome, custom_maximized);
                }
                if state.content_fullscreen {
                    set_fullscreen_z(&window, true);
                } else {
                    keep_frameless(&window);
                }
                apply_layout_inner(
                    &chrome,
                    chrome_hwnd,
                    &content_views,
                    &state,
                    &layout_config,
                    &window,
                    !restored_from_minimize,
                );
                sync_app_panel_views(
                    &app_panel_views,
                    &mut app_panel_suspended,
                    &state,
                    &window,
                    &layout_config,
                );
                #[cfg(windows)]
                legacy::sync(&mut legacy_hosts, &state, &window, &layout_config, &proxy_main);
            }

            Event::WindowEvent {
                event: WindowEvent::Focused(true),
                window_id,
                ..
            } if window_id == window.id() => {
                tighten_native_save_as_expiry();
                taskbar_attention.clear(&window);
                // Another window may have changed settings while this one was in the background.
                let zoom_before = state.settings.appearance.zoom_level;
                let theme_before = std::mem::discriminant(&state.settings.appearance.theme);
                let glass_before = state.settings.appearance.transparent_glass;
                let ad_blocker_before = state.settings.privacy.ad_blocker_enabled;
                let generation = state.trust.lock().unwrap().clear_generation;
                if state.reload_settings() {
                    if ad_blocker_before != state.settings.privacy.ad_blocker_enabled {
                        // Another window toggled uBOL in the shared browser process, so drop
                        // any cached counter WebView tied to the old extension instance.
                        normal_ubol.counter = None;
                        incognito_ubol.counter = None;
                    }
                    sync_media_setting(&state.settings.downloads, &content_views, &mut media_probe);
                    #[cfg(windows)]
                    if generation != state.trust.lock().unwrap().clear_generation {
                        clear_all_certificate_decisions(&chrome, &content_views, &app_panel_views, &popups, &state.trust);
                    }
                    // The permission handler reads this process-local copy, not state.settings.
                    #[cfg(windows)]
                    {
                        set_permission_policy(&state.settings);
                        sync_live_profile_permissions(&chrome, &content_views, &state);
                    }
                    #[cfg(windows)]
                    {
                        let theme_reloaded =
                            theme_before != std::mem::discriminant(&state.settings.appearance.theme);
                        let glass_reloaded =
                            glass_before != state.settings.appearance.transparent_glass;
                        if theme_reloaded {
                            let theme = webview_theme(&state.settings.appearance.theme);
                            for wv in content_views.values() {
                                let _ = wv.set_theme(theme);
                            }
                            for popup in popups.values() {
                                let _ = popup.content.set_theme(theme);
                            }
                        }
                        if theme_reloaded || glass_reloaded {
                            state.glass_active = set_window_surface(
                                &window,
                                webview_theme(&state.settings.appearance.theme),
                                state.settings.appearance.transparent_glass,
                                state.content_fullscreen,
                            );
                            if state.settings.appearance.transparent_glass {
                                clear_chrome_background(&chrome);
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = (theme_before, glass_before);
                    let zoom = state.settings.appearance.zoom_level;
                    if zoom != zoom_before {
                        // Same as SetDefaultZoom: tabs with their own zoom keep it.
                        for (id, wv) in &content_views {
                            if !state.zoom_levels.contains_key(id) {
                                let _ = wv.zoom(zoom);
                            }
                        }
                    }
                    state.push_state_to_chrome(&chrome);
                    apply_layout(&chrome, chrome_hwnd, &content_views, &state, &layout_config, &window);
                }
                if chrome_owns_content(&state) {
                    return;
                }
                if let Some(id) = state.tab_manager.active_tab_id.clone() {
                    if let Some(wv) = content_views.get(&id) {
                        if suspended_tabs.remove(&id) {
                            state.tab_manager.wake_tab(&id);
                            wake_content_webview(wv);
                            state.push_state_to_chrome(&chrome);
                        }
                        let _ = wv.focus();
                    }
                    #[cfg(windows)]
                    if let Some(&hwnd) = content_hwnds.get(&id) {
                        repaint_content_webview(hwnd);
                    }
                }
            }

            Event::WindowEvent {
                event: WindowEvent::ThemeChanged(_),
                window_id,
                ..
            } if window_id == window.id() => {
                #[cfg(windows)]
                if matches!(state.settings.appearance.theme, crate::config::Theme::System) {
                    for wv in content_views.values() {
                        let _ = wv.set_theme(WebViewTheme::Auto);
                    }
                    for popup in popups.values() {
                        popup.sync_theme(WebViewTheme::Auto);
                    }
                    let glass_active = set_window_surface(
                        &window,
                        WebViewTheme::Auto,
                        state.settings.appearance.transparent_glass,
                        state.content_fullscreen,
                    );
                    if state.glass_active != glass_active {
                        state.glass_active = glass_active;
                        state.push_state_to_chrome(&chrome);
                    }
                }
            }

            Event::WindowEvent {
                event: WindowEvent::ScaleFactorChanged { .. },
                ..
            } => {
                if state.content_fullscreen {
                    set_fullscreen_z(&window, true);
                } else {
                    keep_frameless(&window);
                }
                apply_layout(
                    &chrome,
                    chrome_hwnd,
                    &content_views,
                    &state,
                    &layout_config,
                    &window,
                );
                sync_app_panel_views(
                    &app_panel_views,
                    &mut app_panel_suspended,
                    &state,
                    &window,
                    &layout_config,
                );
                #[cfg(windows)]
                legacy::sync(&mut legacy_hosts, &state, &window, &layout_config, &proxy_main);
            }

            Event::WindowEvent {
                event: WindowEvent::Focused(false),
                window_id,
                ..
            } if window_id == window.id() => {
                context_menu_subframe_tab = None;
                clear_pending_context_menu();
                let _ = chrome.evaluate_script(
                    "window.__neura&&window.__neura.closeContextMenu&&window.__neura.closeContextMenu()",
                );
            }

            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if close_gate.window_close_must_wait(
                    &state,
                    &content_views,
                    &suspended_tabs,
                    &window,
                    &chrome,
                    &rt,
                    &proxy_main,
                ) {
                    return;
                }
                context_menu_subframe_tab = None;
                clear_pending_context_menu();
                let _ = window.set_visible(false);
                #[cfg(windows)]
                destroy_popup_shadow();
                #[cfg(windows)]
                native_inspector::close_all();
                if !new_window {
                    save_window_size(&window, &mut state, custom_maximized);
                    save_session(&state);
                }
                push_cloud_sync(&state, &mut sync_dirty, sync_engine.as_ref(), !new_window);
                save_open_cookies(&content_views, &state, &data_dir);
                #[cfg(windows)]
                {
                    let _ = auth_window.take();
                    clear_pending_popups(false);
                    clear_inflight_popups(false);
                }
                popups.clear();
                close_chrome_controller(&chrome);
                normal_ubol.close_pages();
                incognito_ubol.close_pages();
                #[cfg(windows)]
                legacy_hosts.clear();
                main_watchdog.shutdown();
                shutdown_webview2(
                    crash_sentinel.as_deref(),
                    &[webview_data_dir.as_path(), incognito_data_dir.as_path()],
                    &mut content_views,
                    &mut content_hwnds,
                    &mut app_panel_views,
                    &mut content_web_context,
                    &mut incognito_web_context,
                );
                wipe_incognito(&data_dir, &state);
                clear_media_controls(&mut media_controls);
                finish_cloud_sync(&rt, sync_engine.take().map(cloud::engine::Engine::finish));
                exit_now();
            }

            _ => {}
        }
    }
