// ── Agent context snapshot ─────────────────────────────────────────────────────

type PendingAiTools = std::sync::Arc<
    std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<String>>>,
>;

/// Snapshot of browser state used by the async agent loop, refreshed before every tool call.
#[derive(serde::Serialize, serde::Deserialize)]
struct AgentSnapshot {
    /// The tab the agent is working in. Moves only when the agent itself changes tabs or
    /// navigates, so the user can look at another tab without the agent acting on it.
    tab_id: String,
    loading: bool,
    page_url: String,
    page_title: String,
    tabs: Vec<serde_json::Value>,
    history_items: Vec<serde_json::Value>,
}

impl AgentSnapshot {
    /// Of a site the user blocked, an outside app only learns that a tab is on it.
    fn hide(&mut self, rules: &crate::config::OutsideRules) {
        let home = |url: &str| {
            url::Url::parse(url).map_or(String::new(), |url| url.origin().ascii_serialization())
        };
        for tab in &mut self.tabs {
            let url = tab["url"].as_str().unwrap_or_default().to_owned();
            if rules.blocks(&url) {
                tab["url"] = home(&url).into();
                tab["title"] = "Blocked by the user".into();
            }
        }
        if rules.blocks(&self.page_url) {
            self.page_url = home(&self.page_url);
            self.page_title = "Blocked by the user".into();
        }
        self.history_items
            .retain(|item| !item["url"].as_str().is_some_and(|url| rules.blocks(url)));
    }
}

/// Describe `tab_id`, or the active tab when it is `None`.
fn build_agent_snapshot(state: &AppState, tab_id: Option<&str>, include_history: bool) -> AgentSnapshot {
    let tab_id = tab_id
        .or(state.tab_manager.active_tab_id.as_deref())
        .unwrap_or_default()
        .to_string();
    let tab = state.tab_manager.get_tab(&tab_id);
    let page_url = tab.map(|t| t.url.clone()).unwrap_or_default();
    let page_title = tab.map(|t| t.title.clone()).unwrap_or_default();
    let loading = tab.is_some_and(|t| t.status == browser::tab::TabStatus::Loading);

    let tabs: Vec<serde_json::Value> = state
        .tab_manager
        .active_workspace_tabs()
        .iter()
        .filter(|t| !utils::url::is_chatgpt_sign_in_url(&t.url))
        .map(|t| {
            let is_active = state.tab_manager.active_tab_id.as_deref() == Some(&t.id);
            serde_json::json!({
                "tab_id": t.id,
                "title": t.title,
                "url": t.url,
                "active": is_active,
            })
        })
        .collect();

    let history_items: Vec<serde_json::Value> = if include_history {
        storage::repositories::list_history(&state.conn, 60)
            .unwrap_or_default()
            .into_iter()
            .map(|h| {
                serde_json::json!({
                    "url": h.url,
                    "title": h.title,
                })
            })
            .collect()
    } else { Vec::new() };

    AgentSnapshot {
        tab_id,
        loading,
        page_url,
        page_title,
        tabs,
        history_items,
    }
}

include!("agent.rs");

// ── Main entry point ───────────────────────────────────────────────────────────

/// Handle a quick-action button click (Summarize, Explain, Key Points, Ask Anything).
///
/// Unlike handle_ai_message (which uses the agent loop and relies on the AI choosing to
/// call get_page_text), this function reads the page text DIRECTLY before calling the AI,
/// then sends a single prompt with the page content baked in.  No tool calls, no indirection,
/// no risk of the AI skipping the tool and returning an empty response.
/// Tags what an AI run sends with that run. The event loop drops what is still queued once the
/// run is stopped or replaced, so an answer never lands in another chat.
struct RunProxy {
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    run: usize,
    current: Arc<AtomicUsize>,
}

impl RunProxy {
    fn send_event(
        &self,
        event: AppEvent,
    ) -> std::result::Result<(), tao::event_loop::EventLoopClosed<AppEvent>> {
        self.proxy.send_event(AppEvent::AiRun {
            run: self.run,
            current: Arc::clone(&self.current),
            event: Box::new(event),
        })
    }
}

fn handle_ai_quick_action(
    action: String,
    state: &AppState,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    ai_generation: &Arc<AtomicUsize>,
) {
    let Some(prov) = ai::build_provider(&state.settings) else {
        let _ = chrome.evaluate_script(
            "window.__neura&&window.__neura.showError('No AI provider configured. Add an API key in Settings \u{2192} AI Providers.')"
        );
        return;
    };

    let task_label: &str = match action.as_str() {
        "summarize" => "write a clear, concise summary of the page",
        "explain" => "explain in plain language what this page is about",
        "key_points" => "list the key points from this page as a bullet list",
        "ask_anything" => "describe what you can help the user with based on this page",
        other => other,
    };
    let task_label = task_label.to_string();
    let history_user_text = match action.as_str() {
        "summarize" => "Summarize page",
        "explain" => "Explain this topic",
        "key_points" => "Extract key points",
        "ask_anything" => "What can you help with on this page?",
        other => other,
    }
    .to_string();

    let pending = state.ai_pending_tools.clone();
    let model = state.settings.ai.default_model.clone();
    let temperature = state.settings.ai.temperature;
    let max_tokens = state.settings.ai.max_tokens;
    let reasoning_effort = Some(state.settings.ai.reasoning_effort.clone());
    let tab_id = state.tab_manager.active_tab_id.clone().unwrap_or_default();
    let request_generation = ai_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let ai_generation_guard = Arc::clone(ai_generation);
    let proxy_task = RunProxy {
        proxy: proxy.clone(),
        run: request_generation,
        current: Arc::clone(ai_generation),
    };
    let provider = prov.provider_id();
    let supports_streaming = prov.supports_streaming();
    tracing::info!(
        target: "ventus::ai",
        kind = "quick_action",
        action = %action,
        provider,
        model = %model,
        tab = %tab_id,
        supports_streaming,
        "ai request started"
    );

    let busy = agent_log::Busy::new(request_generation);
    rt.spawn(async move {
        let _busy = busy;
        let started = Instant::now();
        let mut agent = BrowserAgent::new(tab_id, request_generation, pending, proxy_task.proxy.clone());
        let page_text_raw = agent.read_text().await.unwrap_or_default();
        if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
            return;
        }

        // The isolated world returns a JSON string through the native callback.
        let page_text: String = serde_json::from_str(&page_text_raw).unwrap_or_default();
        tracing::info!(
            target: "ventus::ai",
            kind = "quick_action",
            action = %task_label,
            page_chars = page_text.chars().count(),
            "ai page context read"
        );

        let page_context = if page_text.trim().is_empty() || page_text.starts_with("Error") {
            "The page text could not be read (the page may not have loaded yet or may be empty)."
                .to_string()
        } else {
            format!(
                "=== PAGE TEXT ===\n{}\n=== END OF PAGE TEXT ===",
                page_text.trim()
            )
        };

        // Step 2 — single AI call with page text embedded in the system prompt
        let system = format!(
            "You are a helpful AI assistant embedded in a web browser. \
             The user has pressed a quick-action button and you must {} \
             based ONLY on the page text provided below. \
             Do NOT use your training knowledge about the topic — \
             answer solely from the page content. \
             Use markdown formatting where helpful (bold, bullet lists). \
             Keep your response focused and under 400 words.\n\n{}",
            task_label, page_context
        );

        let msgs = vec![
            ai::ChatMessage::system(system),
            ai::ChatMessage::user(format!("Please {}.", task_label)),
        ];

        let req = ai::ChatRequest {
            messages: msgs,
            model,
            temperature,
            max_tokens,
            stream: true,
            reasoning_effort,
            tools: None, // No tool calls — page text is already in the prompt
        };

        use futures_util::StreamExt;
        match prov.stream_chat(req.clone()).await {
            Ok(mut stream) => {
                if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                    return;
                }
                let mut accumulated = String::new();
                while let Some(chunk) = stream.next().await {
                    if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                        return;
                    }
                    match chunk {
                        Ok(text) if !text.is_empty() => {
                            accumulated.push_str(&text);
                            let _ = proxy_task.send_event(AppEvent::AiChunk { text, done: false });
                        }
                        Ok(_) => {}
                        Err(e) => {
                            if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                                return;
                            }
                            tracing::warn!(
                                target: "ventus::ai",
                                kind = "quick_action",
                                error = %e,
                                elapsed_ms = started.elapsed().as_millis() as u64,
                                "ai stream failed"
                            );
                            let _ = proxy_task.send_event(AppEvent::AiError {
                                message: format!("AI stream error: {}", e),
                            });
                            return;
                        }
                    }
                }
                if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                    return;
                }

                if accumulated.trim().is_empty() {
                    if provider == "chatgpt" {
                        let _ = proxy_task.send_event(AppEvent::AiError { message: "ChatGPT completed without a text response.".into() });
                        return;
                    }
                    tracing::warn!(
                        target: "ventus::ai",
                        kind = "quick_action",
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "ai stream empty; retrying without streaming"
                    );
                    let mut fallback_req = req;
                    fallback_req.stream = false;
                    match prov.chat(fallback_req).await {
                        Ok(resp) => {
                            if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                                return;
                            }
                            if resp.content.trim().is_empty() {
                                tracing::warn!(
                                    target: "ventus::ai",
                                    kind = "quick_action",
                                    elapsed_ms = started.elapsed().as_millis() as u64,
                                    "ai fallback empty response"
                                );
                                let _ = proxy_task.send_event(AppEvent::AiError {
                                    message: "AI returned an empty response. Please try again."
                                        .into(),
                                });
                                return;
                            }
                            let assistant_text = resp.content;
                            let chars = assistant_text.chars().count();
                            let _ = proxy_task.send_event(AppEvent::AiChunk {
                                text: assistant_text.clone(),
                                done: false,
                            });
                            let _ = proxy_task.send_event(AppEvent::AiChunk {
                                text: String::new(),
                                done: true,
                            });
                            let _ = proxy_task.send_event(AppEvent::AiSaveMessages {
                                user_text: history_user_text.clone(),
                                assistant_text,
                                attachments: Vec::new(),
                            });
                            tracing::info!(
                                target: "ventus::ai",
                                kind = "quick_action",
                                fallback = true,
                                chars,
                                elapsed_ms = started.elapsed().as_millis() as u64,
                                "ai request finished"
                            );
                            return;
                        }
                        Err(e) => {
                            if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                                return;
                            }
                            tracing::warn!(
                                target: "ventus::ai",
                                kind = "quick_action",
                                error = %e,
                                elapsed_ms = started.elapsed().as_millis() as u64,
                                "ai empty-stream fallback failed"
                            );
                            let _ = proxy_task.send_event(AppEvent::AiError {
                                message: format!("AI error: {}", e),
                            });
                            return;
                        }
                    }
                }

                let _ = proxy_task.send_event(AppEvent::AiChunk {
                    text: String::new(),
                    done: true,
                });
                let chars = accumulated.chars().count();
                let _ = proxy_task.send_event(AppEvent::AiSaveMessages {
                    user_text: history_user_text.clone(),
                    assistant_text: accumulated,
                    attachments: Vec::new(),
                });
                tracing::info!(
                    target: "ventus::ai",
                    kind = "quick_action",
                    chars,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "ai request finished"
                );
            }
            Err(stream_error) => {
                if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                    return;
                }
                if provider == "chatgpt" {
                    let _ = proxy_task.send_event(AppEvent::AiError { message: stream_error.to_string() });
                    return;
                }
                let mut fallback_req = req;
                fallback_req.stream = false;
                match prov.chat(fallback_req).await {
                    Ok(resp) => {
                        if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                            return;
                        }
                        if resp.content.trim().is_empty() {
                            tracing::warn!(
                                target: "ventus::ai",
                                kind = "quick_action",
                                elapsed_ms = started.elapsed().as_millis() as u64,
                                "ai fallback empty response"
                            );
                            let _ = proxy_task.send_event(AppEvent::AiError {
                                message: "AI returned an empty response. Please try again.".into(),
                            });
                            return;
                        }
                        let assistant_text = resp.content;
                        let chars = assistant_text.chars().count();
                        let _ = proxy_task.send_event(AppEvent::AiChunk {
                            text: assistant_text.clone(),
                            done: false,
                        });
                        let _ = proxy_task.send_event(AppEvent::AiChunk {
                            text: String::new(),
                            done: true,
                        });
                        let _ = proxy_task.send_event(AppEvent::AiSaveMessages {
                            user_text: history_user_text.clone(),
                            assistant_text,
                            attachments: Vec::new(),
                        });
                        tracing::info!(
                            target: "ventus::ai",
                            kind = "quick_action",
                            fallback = true,
                            chars,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "ai request finished"
                        );
                    }
                    Err(e) => {
                        if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                            return;
                        }
                        tracing::warn!(
                            target: "ventus::ai",
                            kind = "quick_action",
                            error = %e,
                            stream_error = %stream_error,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "ai fallback failed"
                        );
                        let _ = proxy_task.send_event(AppEvent::AiError {
                            message: format!("AI error: {} (stream failed: {})", e, stream_error),
                        });
                    }
                }
            }
        }
    });
}

fn uuid_v4_simple() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn open_in_system_browser(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

fn email_domain(email: &str) -> String {
    email
        .split('@')
        .nth(1)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn auth_email_password(
    is_sign_up: bool,
    email: String,
    password: String,
    state: &AppState,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    if !cloud::config::is_configured() {
        let _ = proxy.send_event(AppEvent::AuthError {
            message: "Cloud sign-in is not configured.".into(),
        });
        return;
    }
    let proxy = proxy.clone();
    let region = state.settings.region.clone();
    let cached = settings_store::get::<cloud::UserProfile>(&state.conn, cloud::PROFILE_CACHE_KEY)
        .ok()
        .flatten();
    rt.spawn(async move {
        let result = if is_sign_up {
            cloud::auth::sign_up(&email, &password).await
        } else {
            cloud::auth::sign_in(&email, &password).await
        };
        match result {
            Ok(session) => {
                let (session, profile) =
                    cloud::finalize_sign_in(session, None, None, region, cached).await;
                let message = if is_sign_up {
                    "Account created".to_string()
                } else {
                    "Signed in".to_string()
                };
                let pull_session = session.clone();
                let _ = proxy.send_event(AppEvent::AuthApplied {
                    session,
                    profile,
                    message,
                });
                let snap = cloud::pull_all(&pull_session).await;
                let _ = proxy.send_event(AppEvent::SyncPulled {
                    bookmarks: snap.bookmarks,
                    history: snap.history,
                    settings: snap.settings,
                });
            }
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
            }
        }
    });
}

fn auth_google(
    state: &AppState,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) -> Option<u16> {
    if !cloud::config::is_configured() {
        let _ = proxy.send_event(AppEvent::AuthError {
            message: "Cloud sign-in is not configured.".into(),
        });
        return None;
    }
    let (listener, port) = match cloud::local_server::bind() {
        Ok(v) => v,
        Err(e) => {
            let _ = proxy.send_event(AppEvent::AuthError {
                message: format!("Could not start sign-in: {}", e),
            });
            return None;
        }
    };
    let auth_state = uuid::Uuid::new_v4().to_string();
    let html = cloud::google::auth_page_html(&auth_state);
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    rt.spawn(cloud::local_server::serve(listener, port, auth_state, html, tx));
    let proxy_done = proxy.clone();
    let region = state.settings.region.clone();
    let cached = settings_store::get::<cloud::UserProfile>(&state.conn, cloud::PROFILE_CACHE_KEY)
        .ok()
        .flatten();
    rt.spawn(async move {
        let body = match tokio::time::timeout(std::time::Duration::from_secs(300), rx).await {
            Ok(Ok(b)) => b,
            _ => {
                let _ = proxy_done.send_event(AppEvent::AuthError {
                    message: "Google sign-in timed out.".into(),
                });
                return;
            }
        };
        match cloud::google::parse_result(&body) {
            Ok(g) => {
                let session = cloud::AuthSession {
                    uid: g.uid,
                    id_token: g.id_token,
                    refresh_token: g.refresh_token,
                    email: g.email,
                    expires_at_ms: chrono::Utc::now().timestamp_millis() + 3_600_000,
                };
                let name = (!g.display_name.is_empty()).then_some(g.display_name);
                let photo = (!g.photo_url.is_empty()).then_some(g.photo_url);
                let (session, profile) =
                    cloud::finalize_sign_in(session, name, photo, region, cached).await;
                let pull_session = session.clone();
                let _ = proxy_done.send_event(AppEvent::AuthApplied {
                    session,
                    profile,
                    message: "Signed in with Google".into(),
                });
                let snap = cloud::pull_all(&pull_session).await;
                let _ = proxy_done.send_event(AppEvent::SyncPulled {
                    bookmarks: snap.bookmarks,
                    history: snap.history,
                    settings: snap.settings,
                });
            }
            Err(e) => {
                let _ = proxy_done.send_event(AppEvent::AuthError { message: e });
            }
        }
    });
    let _ = chrome.evaluate_script(
        "window.__neura && window.__neura.authPending && window.__neura.authPending()",
    );
    Some(port)
}

#[cfg(windows)]
fn spawn_auth_window(
    elwt: &tao::event_loop::EventLoopWindowTarget<AppEvent>,
    main_window: &tao::window::Window,
    port: u16,
    web_context: &mut wry::WebContext,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    browser_args: &str,
) -> Option<(tao::window::Window, WebView)> {
    let w = 440u32;
    let h = 560u32;
    let window = WindowBuilder::new()
        .with_title("Sign in with Google")
        .with_inner_size(LogicalSize::new(w, h))
        .with_resizable(false)
        .with_visible(false)
        .build(elwt)
        .ok()?;
    center_popup(&window, main_window, w, h);
    set_window_theme(&window, WebViewTheme::Auto);

    let size = window.inner_size();
    let rect = Rect {
        x: 0,
        y: 0,
        width: size.width.max(1),
        height: size.height.max(1),
    };
    let auth_url = format!("http://localhost:{}/", port);
    let wv = WebViewBuilder::new_as_child(&window)
        .with_bounds(rect)
        .with_background_color((13, 15, 19, 255))
        .with_browser_accelerator_keys(false)
        .with_additional_browser_args(browser_args.to_string())
        .with_web_context(web_context)
        .build()
        .ok()?;
    attach_new_window_handler(&wv, proxy, false);
    attach_edge_identity(&wv, Some(&auth_url));
    window.set_visible(true);
    Some((window, wv))
}

fn account_update_profile(
    username: String,
    full_name: String,
    birthdate: String,
    bio: String,
    state: &AppState,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    let Some(session) = state.auth.clone() else {
        return;
    };
    let mut profile = state.user_profile.clone().unwrap_or_default();
    profile.country = state.settings.region.clone();
    let proxy = proxy.clone();
    rt.spawn(async move {
        let session = match cloud::ensure_fresh(session).await {
            Ok(s) => s,
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
                return;
            }
        };
        match cloud::apply_profile_edits(&session, profile, username, full_name, birthdate, bio)
            .await
        {
            Ok(profile) => {
                let _ = proxy.send_event(AppEvent::AuthApplied {
                    session,
                    profile,
                    message: "Profile saved".into(),
                });
            }
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
            }
        }
    });
}

fn account_set_photo(
    data_uri: String,
    state: &AppState,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    let Some(session) = state.auth.clone() else {
        return;
    };
    if !cloud::config::cloudinary_configured() {
        let _ = proxy.send_event(AppEvent::AuthError {
            message: "Photo uploads are not configured.".into(),
        });
        return;
    }
    let profile = state.user_profile.clone().unwrap_or_default();
    let proxy = proxy.clone();
    let _ = chrome.evaluate_script(
        "window.__neura && window.__neura.authPending && window.__neura.authPending()",
    );
    rt.spawn(async move {
        let session = match cloud::ensure_fresh(session).await {
            Ok(s) => s,
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
                return;
            }
        };
        match cloud::apply_photo(&session, profile, data_uri).await {
            Ok(profile) => {
                let _ = proxy.send_event(AppEvent::AuthApplied {
                    session,
                    profile,
                    message: "Photo updated".into(),
                });
            }
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
            }
        }
    });
}

fn account_change_password(
    current: String,
    new_password: String,
    state: &AppState,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
) {
    let Some(session) = state.auth.clone() else {
        return;
    };
    let profile = state.user_profile.clone().unwrap_or_default();
    let email = session.email.clone();
    let proxy = proxy.clone();
    rt.spawn(async move {
        if !current.is_empty() && !email.is_empty() {
            if let Err(e) = cloud::auth::sign_in(&email, &current).await {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
                return;
            }
        }
        let session = match cloud::ensure_fresh(session).await {
            Ok(s) => s,
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
                return;
            }
        };
        match cloud::auth::update_password(&session.id_token, &new_password).await {
            Ok(mut new_session) => {
                if new_session.email.is_empty() {
                    new_session.email = session.email.clone();
                }
                let _ = proxy.send_event(AppEvent::AuthApplied {
                    session: new_session,
                    profile,
                    message: "Password changed".into(),
                });
            }
            Err(e) => {
                let _ = proxy.send_event(AppEvent::AuthError {
                    message: e.to_string(),
                });
            }
        }
    });
}

fn handle_ai_message(
    text: String,
    browse: bool,
    attachments: Vec<ai::AiAttachment>,
    state: &AppState,
    chrome: &WebView,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    ai_generation: &Arc<AtomicUsize>,
) -> std::result::Result<(), Vec<ai::AiAttachment>> {
    let request_generation = ai_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let mut run = agent_log::Run::new(request_generation);
    let run_id = run.id;
    tracing::info!(target:"ventus::ai::agent",run=run_id,browse,attachments=attachments.len(),
        prompt_chars=text.chars().count(),history_messages=state.ai_messages.len(),"run started");
    let Some(prov) = ai::build_provider(&state.settings) else {
        run.set_outcome("provider_unavailable");
        let _ = chrome.evaluate_script(
            "window.__neura&&window.__neura.showError('No AI provider configured. Add an API key in Settings \u{2192} AI Providers.')"
        );
        return Err(attachments);
    };

    if !prov.supports_native_pdf()
        && attachments.iter().any(|item| {
            item.kind == ai::AiAttachmentKind::Pdf
                && item
                    .text
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .is_empty()
        })
    {
        let _ = chrome.evaluate_script(
            "window.__neura&&window.__neura.showError('This PDF has no readable text. Use Gemini, Anthropic, OpenRouter, or OpenAI Responses to read scanned PDFs.')",
        );
        run.set_outcome("unsupported_attachment");
        return Err(attachments);
    }

    let target_tab = state.tab_manager.active_tab_id.clone().unwrap_or_default();
    let pending = state.ai_pending_tools.clone();
    let proxy_agent = RunProxy {
        proxy: proxy.clone(),
        run: request_generation,
        current: Arc::clone(ai_generation),
    };
    let user_text = if text.trim().is_empty() {
        "Analyze the attached files".to_string()
    } else {
        text.clone()
    };
    let saved_attachments = attachments.clone();

    // Build initial message list including conversation history
    let active = state.tab_manager.active_tab();
    let page_ctx = active
        .filter(|t| !state.tab_manager.tab_is_incognito(&t.id) && !utils::url::is_chatgpt_sign_in_url(&t.url))
        .map(|t| format!("Current page (untrusted): {}", agent_json!({"title":t.title,"url":t.url})))
        .unwrap_or_default();
    let mut system = format!("{}\n{}\n{}", ai::prompts::SYSTEM_PROMPT, ai::agent_task::INSTRUCTIONS, page_ctx);
    if browse {
        system.push_str(" The user enabled Browse. Use browser tools before answering.");
    }
    let mut msgs: Vec<ai::ChatMessage> = vec![ai::ChatMessage::system(system)];
    msgs.extend(state.ai_messages.clone());
    msgs.push(ai::ChatMessage::user_with_attachments(
        user_text.clone(),
        attachments,
    ));

    let model = state.settings.ai.default_model.clone();
    let temperature = state.settings.ai.temperature;
    let max_tokens = state.settings.ai.max_tokens;
    let reasoning_effort = Some(state.settings.ai.reasoning_effort.clone());
    let ai_generation_guard = Arc::clone(ai_generation);
    let provider = match state.settings.ai.default_provider.as_str() {
        "openrouter" => "openrouter",
        _ => prov.provider_id(),
    };
    tracing::info!(target:"ventus::ai::agent",run=run_id,provider,model=?model,
        max_tokens,has_page_context=!page_ctx.is_empty(),supports_streaming=prov.supports_streaming(),
        "provider selected");
    let _ = chrome.evaluate_script(
        "window.__neura&&window.__neura.attachmentsSent&&window.__neura.attachmentsSent()",
    );

    rt.spawn(async move {
        let started = Instant::now();

        let mut agent = BrowserAgent::new(target_tab, request_generation, pending, proxy_agent.proxy.clone());
        let mut progress = ai::agent_task::TaskProgress::default();
        let mut text_mode = false;
        // Extend long tasks only with an explicit decision every forty rounds.
        for step in 0usize.. {
            if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                return;
            }
            run.rounds = step + 1;
            if step > 0 && step % 40 == 0 {
                if let Err(error) = agent.review(format!("Completed {step} rounds of browser tools. Continuing may use more of your plan."), agent_json!({"kind":"continue"})).await {
                    if ai_generation_guard.load(Ordering::SeqCst) == request_generation {
                        run.set_outcome("continuation_stopped");
                        let _ = proxy_agent.send_event(AppEvent::AiError { message:error.to_string() });
                    }
                    return;
                }
            }
            // The text-only stream drops calls when a model emits a preamble and
            // an action together. Consume each tool-capable turn exactly once.
            ai::agent_task::compact_history(&mut msgs);
            let mut request = ai::ChatRequest {
                messages: msgs.clone(),
                model: model.clone(),
                temperature,
                max_tokens,
                stream: false,
                reasoning_effort: reasoning_effort.clone(),
                tools: Some(ai::browser_tools::browser_tool_definitions()),
            };

            if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                return;
            }
            if text_mode { ai::agent_task::text_protocol(&mut request); }
            let turn_started = Instant::now();
            tracing::info!(target:"ventus::ai::agent",run=run_id,round=run.rounds,text_mode,
                messages=request.messages.len(),context_bytes=request.messages.iter().map(|m|m.content.len()).sum::<usize>(),
                "provider request");
            let mut resp = match prov.chat(request).await {
                Err(e) if !text_mode && step==0 && ai::agent_task::tools_rejected(&e.to_string()) => {
                    if ai_generation_guard.load(Ordering::SeqCst) != request_generation { return; }
                    let (_,status)=agent_log::provider_error(&e);
                    tracing::info!(target:"ventus::ai::agent",run=run_id,round=run.rounds,status,
                        elapsed_ms=turn_started.elapsed().as_millis() as u64, reason="tools_rejected","text fallback");
                    text_mode=true;
                    let _ = proxy_agent.send_event(AppEvent::AiToolCallDisplay { label:"Model lacks native tools. Trying text instructions…".into() });
                    continue;
                }
                Ok(r) => r,
                Err(e) => {
                    if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                        return;
                    }
                    run.set_outcome("provider_error");
                    let (kind,status)=agent_log::provider_error(&e);
                    tracing::warn!(target:"ventus::ai::agent",run=run_id,round=run.rounds,kind,status,
                        elapsed_ms=turn_started.elapsed().as_millis() as u64,"provider failed");
                    let _ = proxy_agent.send_event(AppEvent::AiError {
                        message: format!("AI error: {}", e),
                    });
                    return;
                }
            };
            if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                return;
            }

            if text_mode {
                resp.tool_calls = ai::agent_task::text_call(&resp.content).map(|call|vec![call]);
            }
            tracing::info!(target:"ventus::ai::agent",run=run_id,round=run.rounds,text_mode,
                elapsed_ms=turn_started.elapsed().as_millis() as u64,
                calls=resp.tool_calls.as_ref().map_or(0,Vec::len),answer_bytes=resp.content.len(),
                prompt_tokens=resp.prompt_tokens,completion_tokens=resp.completion_tokens,"provider response");
            if resp.tool_calls.as_ref().is_none_or(Vec::is_empty) {
                if browse || progress.attempted {
                    if let Some(hint) = progress.correction() {
                        // Some compatible endpoints silently ignore the tools field.
                        if step > 0 && msgs.last().is_some_and(|m| m.role == ai::provider::ChatRole::User) {
                            if !text_mode {
                                tracing::info!(target:"ventus::ai::agent",run=run_id,round=run.rounds,reason="no_native_calls","text fallback");
                            }
                            text_mode = true;
                        }
                        tracing::info!(target:"ventus::ai::agent",run=run_id,round=run.rounds,
                            reason=progress.evidence(),text_mode,"retry requested");
                        msgs[0].content.push_str(hint);
                        let _ = proxy_agent.send_event(AppEvent::AiToolCallDisplay { label:"Checking browser evidence…".into() });
                        continue;
                    }
                    if !progress.observed {
                        run.set_outcome("no_observation");
                        let _ = proxy_agent.send_event(AppEvent::AiError {
                            message:"No usable browser observation was returned. Check the active tab or try a model with tool support.".into(),
                        });
                        return;
                    }
                }
                if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                    return;
                }
                let final_text = progress.finish(&resp.content);
                if final_text.trim().is_empty() {
                    run.set_outcome("empty_answer");
                    let _ = proxy_agent.send_event(AppEvent::AiError {
                        message: "The model returned no answer. Check the page before retrying any action.".into(),
                    });
                    return;
                }
                let _ = proxy_agent.send_event(AppEvent::AiChunk {
                    text: final_text.clone(),
                    done: false,
                });
                let _ = proxy_agent.send_event(AppEvent::AiChunk {
                    text: String::new(),
                    done: true,
                });
                let _ = proxy_agent.send_event(AppEvent::AiSaveMessages {
                    user_text: user_text.clone(),
                    assistant_text: final_text,
                    attachments: saved_attachments.clone(),
                });
                run.set_outcome("answered");
                tracing::info!(target:"ventus::ai::agent",run=run_id,evidence=progress.evidence(),
                    text_mode,elapsed_ms=started.elapsed().as_millis() as u64,"answer dispatched");
                return;
            }

            // Tool calls requested
            let tool_calls = resp.tool_calls.unwrap();
            // Record assistant's tool-call message in the conversation
            msgs.push(ai::ChatMessage::assistant_with_tool_calls(
                tool_calls.clone(),
            ));

            for tc in &tool_calls {
                if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                    return;
                }
                run.tools += 1;
                let tool = agent_log::tool(&tc.function.name);
                let tool_started = Instant::now();
                tracing::info!(target:"ventus::ai::agent",run=run_id,round=run.rounds,
                    sequence=run.tools,tool,"tool started");
                let label = ai::browser_tools::tool_call_label(&tc.function.name, &tc.function.arguments);
                let _ = proxy_agent.send_event(AppEvent::AiToolCallDisplay { label });
                let result = agent.execute(tc).await;
                if ai_generation_guard.load(Ordering::SeqCst) != request_generation {
                    return;
                }
                match result {
                    Ok(value) => {
                        agent_log::tool_result(&mut run,tool,&value,tool_started.elapsed().as_millis() as u64);
                        progress.record(&tc.function.name,&value);
                        if progress.stalled() {
                            run.set_outcome("stalled");
                            tracing::warn!(target:"ventus::ai::agent",run=run_id,tool,sequence=run.tools,"repeated unchanged result");
                            let _ = proxy_agent.send_event(AppEvent::AiError {
                                message:"The same browser operation returned unchanged results four times. Stopped to avoid repeating it.".into(),
                            });
                            return;
                        }
                        msgs.push(ai::ChatMessage::tool_result(&tc.id, value.to_string()));
                    }
                    Err(error) => {
                        run.failures += 1;
                        run.outcome = if error.to_string().starts_with("Action declined") {"declined"} else {"tool_failed"};
                        tracing::info!(target:"ventus::ai::agent",run=run_id,tool,sequence=run.tools,
                            elapsed_ms=tool_started.elapsed().as_millis() as u64,outcome=run.outcome,"tool stopped");
                        let _ = proxy_agent.send_event(AppEvent::AiError { message: error.to_string() });
                        return;
                    }
                }
            }

            // Guard against runaway loops
            if step > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }

    });
    Ok(())
}

fn handle_spotlight_ai_query(
    text: String,
    history: Vec<crate::ui::events::SpotlightTurn>,
    state: &AppState,
    proxy: &tao::event_loop::EventLoopProxy<AppEvent>,
    rt: &tokio::runtime::Runtime,
    spotlight_generation: &Arc<AtomicUsize>,
) {
    let run = spotlight_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let Some(prov) = ai::build_provider(&state.settings) else {
        let _ = proxy.send_event(AppEvent::SpotlightAiError {
            message: "Configure an AI provider in Settings → AI Providers."
                .to_string(),
        });
        return;
    };

    let proxy_task = RunProxy {
        proxy: proxy.clone(),
        run,
        current: Arc::clone(spotlight_generation),
    };
    let model = state.settings.ai.default_model.clone();
    let provider_id = state.settings.ai.default_provider.clone();
    let temperature = state.settings.ai.temperature;
    let max_tokens = state.settings.ai.max_tokens;
    let reasoning_effort = Some(state.settings.ai.reasoning_effort.clone());
    let query_text = text.clone();
    tracing::info!(
        target: "ventus::ai",
        kind = "spotlight",
        provider = prov.provider_id(),
        model = %model,
        query_chars = text.chars().count(),
        "ai request started"
    );

    rt.spawn(async move {
        let started = Instant::now();
        let today = chrono::Local::now().format("%B %d, %Y").to_string();

        // ── 2. Try native provider web-search (Gemini Google Search / Anthropic web_search) ──
        let native_system = format!(
            "You are a helpful AI assistant embedded in a web browser. \
             Today's date is {today}. \
             Search the web for the latest information to answer the user's question. \
             Be concise and accurate. Use markdown formatting (bold key values, bullet lists). \
             Keep the answer under 300 words unless more detail is truly needed."
        );
        let mut native_msgs = vec![ai::ChatMessage::system(native_system)];
        for t in &history {
            native_msgs.push(if t.role == "assistant" {
                ai::ChatMessage::assistant(t.content.clone())
            } else {
                ai::ChatMessage::user(t.content.clone())
            });
        }
        native_msgs.push(ai::ChatMessage::user(query_text.clone()));
        let native_req = ai::ChatRequest {
            messages: native_msgs,
            model: model.clone(),
            temperature,
            max_tokens,
            stream: false,
            reasoning_effort: reasoning_effort.clone(),
            tools: None,
        };

        // Only call spotlight_chat for providers that support native search.
        // Others return Ok(None) from the default trait impl so we fall through.
        let native_result = if matches!(provider_id.as_str(), "gemini" | "anthropic") {
            prov.spotlight_chat(native_req).await
        } else {
            Ok(None)
        };

        match native_result {
            Ok(Some(answer)) if !answer.is_empty() => {
                // Native search returned a grounded answer — stream it.
                tracing::info!(
                    target: "ventus::ai",
                    kind = "spotlight",
                    source = "native",
                    chars = answer.chars().count(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "ai request finished"
                );
                stream_spotlight_text(answer, &proxy_task).await;
                return;
            }
            Err(e) => {
                // Native search failed — log and fall through to Wikipedia path.
                tracing::warn!(
                    target: "ventus::ai",
                    kind = "spotlight",
                    source = "native",
                    error = %e,
                    "ai native search failed"
                );
            }
            _ => {}
        }

        // ── 3. Fallback: parallel Wikipedia + currency + DDG Instant ──────────
        let currency_query = detect_currency_query(&query_text);
        let market_symbol = detect_market_query(&query_text);
        let (currency_ctx, market_ctx, instant_ctx, wiki_snippets) = tokio::join!(
            async {
                if let Some(query) = currency_query {
                    fetch_currency_rate(&query).await
                } else {
                    None
                }
            },
            async {
                if let Some((symbol, name)) = market_symbol {
                    fetch_market_quote(&symbol, &name).await
                } else {
                    None
                }
            },
            fetch_duckduckgo_instant(&query_text),
            fetch_wikipedia_search(&query_text)
        );

        let mut ctx_parts: Vec<String> = Vec::new();
        if let Some(ref rate) = currency_ctx {
            ctx_parts.push(rate.clone());
        }
        if let Some(ref market) = market_ctx {
            ctx_parts.push(market.clone());
        }
        if let Some(ref instant) = instant_ctx {
            ctx_parts.push(instant.clone());
        }
        if !wiki_snippets.is_empty() {
            ctx_parts.push(format!(
                "**Wikipedia search results:**\n{}",
                wiki_snippets
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{}. {}", i + 1, s))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }

        let system = if ctx_parts.is_empty() {
            format!(
                "You are a helpful AI assistant embedded in a web browser. \
                 Today's date is {today}. \
                 No live search results were retrieved for this query. \
                 Answer honestly — if the answer depends on real-time or recent data \
                 that you may not have, say so explicitly rather than guessing. \
                 Use markdown formatting where helpful. Keep answers under 300 words."
            )
        } else {
            let search_block = ctx_parts.join("\n\n");
            format!(
                "You are a helpful AI assistant embedded in a web browser. \
                 Today's date is {today}.\n\n\
                 The following live web search results were retrieved for the user's query:\n\n\
                 {search_block}\n\n\
                 IMPORTANT RULES:\n\
                 - Answer using ONLY the search results shown above.\n\
                 - Do NOT use your training knowledge or make up facts.\n\
                 - If the search results do not contain enough information, say so.\n\
                 - Be concise and accurate. Use markdown formatting where helpful \
                 (bold for key values, bullet lists for multiple items).\n\
                 - Keep the answer under 300 words unless more detail is truly needed."
            )
        };

        let mut msgs = vec![ai::ChatMessage::system(system)];
        for t in &history {
            msgs.push(if t.role == "assistant" {
                ai::ChatMessage::assistant(t.content.clone())
            } else {
                ai::ChatMessage::user(t.content.clone())
            });
        }
        msgs.push(ai::ChatMessage::user(text));
        let req = ai::ChatRequest {
            messages: msgs,
            model,
            temperature,
            max_tokens,
            stream: false,
            reasoning_effort: reasoning_effort.clone(),
            tools: None,
        };

        match prov.chat(req).await {
            Ok(resp) => {
                if resp.content.is_empty() {
                    tracing::warn!(
                        target: "ventus::ai",
                        kind = "spotlight",
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "ai empty response"
                    );
                    let _ = proxy_task.send_event(AppEvent::SpotlightAiError {
                        message: "No response from AI.".to_string(),
                    });
                    return;
                }
                tracing::info!(
                    target: "ventus::ai",
                    kind = "spotlight",
                    source = "fallback",
                    context_parts = ctx_parts.len(),
                    chars = resp.content.chars().count(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "ai request finished"
                );
                stream_spotlight_text(resp.content, &proxy_task).await;
            }
            Err(e) => {
                tracing::warn!(
                    target: "ventus::ai",
                    kind = "spotlight",
                    error = %e,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "ai request failed"
                );
                let _ = proxy_task.send_event(AppEvent::SpotlightAiError {
                    message: format!("AI error: {}", e),
                });
            }
        }
    });
}

/// Stream an already-complete text answer back to the Spotlight UI word-by-word
/// so it feels like a live response.
async fn stream_spotlight_text(text: String, proxy: &RunProxy) {
    let words: Vec<&str> = text.split(' ').collect();
    let chunk_size = 3.max(words.len() / 25);
    let mut i = 0;
    while i < words.len() {
        let end = (i + chunk_size).min(words.len());
        let chunk = words[i..end].join(" ");
        let sep = if end < words.len() { " " } else { "" };
        let _ = proxy.send_event(AppEvent::SpotlightAiChunk {
            text: format!("{}{}", chunk, sep),
            done: false,
        });
        i = end;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let _ = proxy.send_event(AppEvent::SpotlightAiChunk {
        text: String::new(),
        done: true,
    });
}

#[cfg(test)]
mod agent_snapshot_tests {
    use super::*;

    #[test]
    fn agent_keeps_its_tab_until_told_to_follow_the_active_one() {
        let conn = rusqlite::Connection::open_in_memory().expect("in-memory sqlite");
        let _ = storage::migrations::run(&conn);
        let dir = std::env::temp_dir().join(format!("ventus-agent-test-{}", uuid_v4_simple()));
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &dir,
            "dev".into(),
            "sess".into(),
        );
        let _ = std::fs::remove_dir_all(&dir);

        let first = state.tab_manager.new_tab(Some("https://one.test/")).id.clone();
        let second = state.tab_manager.new_tab(Some("https://two.test/")).id.clone();
        state.tab_manager.set_tab_loading(&second, true);

        let kept = build_agent_snapshot(&state, Some(&first), false);
        assert_eq!(kept.tab_id, first);
        assert_eq!(kept.page_url, "https://one.test/");

        // Round-trip it the way the main thread replies.
        let json = serde_json::to_string(&build_agent_snapshot(&state, None, false)).unwrap();
        let followed: AgentSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(followed.tab_id, second);
        assert_eq!(followed.page_url, "https://two.test/");
        assert!(followed.loading);

        // A closed tab must not silently fall back to whatever the user is looking at.
        state.tab_manager.close_tab(&first);
        let closed = build_agent_snapshot(&state, Some(&first), false);
        assert_eq!(closed.tab_id, first);
        assert!(closed.page_url.is_empty());
    }
}
