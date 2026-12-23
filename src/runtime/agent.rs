use serde_json::{json as agent_json, Value as AgentValue};

#[derive(Debug, Clone)]
pub(crate) struct AgentRequest {
    id: String,
    generation: usize,
    tab: String,
    /// Name of the outside app that asks, or `None` for the assistant in the sidebar.
    outside: Option<String>,
    operation: AgentOperation,
}

#[derive(Debug, Clone)]
enum AgentOperation {
    Snapshot(bool),
    Activate(String),
    Review(String, AgentValue),
    Resolve(String),
    Navigate {
        url: String,
        new_tab: bool,
        from: String,
    },
    History {
        back: bool,
        from: String,
    },
    List(&'static str),
    Command(ChromeCommand),
    /// The message box the page has open. With an answer: accept or not, and the text for a prompt.
    Dialog(Option<(bool, String)>),
    Console,
    Protocol(&'static str, AgentValue),
}

const DECLINED: &str = "Action declined. Browser task stopped.";
const EXPIRED: &str = "Browser task expired.";
const BLOCKED: &str =
    "The user blocked this site for AI apps. Leave it alone and tell them if the task needs it.";
const TURNED_OFF: &str =
    "The user turned this off for AI apps in Ventus. Do not look for another way. Tell them instead.";
const DIALOG: &str = "The page is waiting for an answer to its message box.";

/// Forgets a request when its caller stops waiting, so a queued action cannot run afterwards.
struct Waiting<'a>(&'a PendingAiTools, &'a str);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(self.1);
        }
    }
}

fn agent_reply(pending: &PendingAiTools, id: &str, reply: AgentValue) {
    if let Ok(mut map) = pending.lock() {
        if let Some(tx) = map.remove(id) {
            let _ = tx.send(reply.to_string());
        }
    }
}

#[cfg(windows)]
fn agent_protocol(
    view: &WebView,
    method: &str,
    params: AgentValue,
    pending: PendingAiTools,
    id: String,
) -> windows::core::Result<()> {
    let core = unsafe { view.controller().CoreWebView2()? };
    let (name, _name) = pcwstr(method);
    let (args, _args) = pcwstr(&params.to_string());
    let callback = webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
        move |status, response| {
            let value = if status.is_ok() {
                serde_json::from_str(&response).ok()
            } else {
                None
            };
            agent_reply(&pending, &id, value.unwrap_or(AgentValue::Null));
            Ok(())
        },
    ));
    unsafe { core.CallDevToolsProtocolMethod(name, args, &callback) }
}

struct BrowserAgent {
    tab: String,
    generation: usize,
    outside: Option<String>,
    pending: PendingAiTools,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    // A context is scoped to the main frame of one document and carries the last scan.
    context: Option<(String, i64)>,
    // References survive navigation so comparison tasks can open multiple results.
    links: Vec<String>,
    uncertain_clicks: Vec<(String, String)>,
    /// The user chose "Allow everything" for this outside app.
    free: bool,
    pointer: bool,
    /// Width of the last screenshot, and of the page in CSS pixels when it was taken.
    shot: Option<(f64, f64)>,
    /// Address and text of the page an outside app was last shown, to report only what changed.
    seen: Option<(String, String)>,
}

impl BrowserAgent {
    fn new(
        tab: String,
        generation: usize,
        pending: PendingAiTools,
        proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    ) -> Self {
        Self {
            tab,
            generation,
            outside: None,
            pending,
            proxy,
            context: None,
            links: Vec::new(),
            uncertain_clicks: Vec::new(),
            free: false,
            pointer: true,
            shot: None,
            seen: None,
        }
    }

    async fn request(&self, operation: AgentOperation) -> anyhow::Result<AgentValue> {
        self.request_on(&self.tab, operation).await
    }

    /// An empty `tab` is the one the user has open.
    async fn request_on(&self, tab: &str, operation: AgentOperation) -> anyhow::Result<AgentValue> {
        let id = uuid_v4_simple();
        let started = Instant::now();
        let run = agent_log::id(self.generation);
        let op = match &operation {
            AgentOperation::Snapshot(false) => "snapshot",
            AgentOperation::Snapshot(true) => "history_snapshot",
            AgentOperation::Activate(_) => "activate",
            AgentOperation::Review(..) => "review",
            AgentOperation::Resolve(_) => "resolve",
            AgentOperation::Navigate {new_tab:true,..} => "new_tab",
            AgentOperation::Navigate {..} => "navigate",
            AgentOperation::History {..} => "history",
            AgentOperation::List(what) => *what,
            AgentOperation::Command(_) => "command",
            AgentOperation::Dialog(_) => "dialog",
            AgentOperation::Console => "console",
            AgentOperation::Protocol(method,_) => *method,
        };
        let timeout = match &operation {
            AgentOperation::Protocol(..) | AgentOperation::Console => 10,
            _ => 600,
        };
        let request = AgentRequest {
            id: id.clone(),
            tab: tab.to_owned(),
            generation: self.generation,
            outside: self.outside.clone(),
            operation,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let _waiting = Waiting(&self.pending, &id);
        if self
            .proxy
            .send_event(AppEvent::AgentRequest(request))
            .is_err()
        {
            tracing::info!(target:"ventus::ai::agent",run,op,"browser closed");
            anyhow::bail!("Browser closed.");
        }
        let reply = tokio::time::timeout(Duration::from_secs(timeout), rx).await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let text = match reply {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => {
                tracing::debug!(target:"ventus::ai::agent",run,op,elapsed_ms,"operation cancelled");
                return Err(error.into());
            }
            Err(_) => {
                tracing::warn!(target:"ventus::ai::agent",run,op,elapsed_ms,"operation timeout");
                anyhow::ensure!(timeout > 10, "The page did not answer in time. Check its state before retrying.");
                anyhow::bail!(EXPIRED);
            }
        };
        let value: AgentValue = serde_json::from_str(&text)?;
        if let Some(error) = value["agent_error"].as_str() {
            tracing::info!(target:"ventus::ai::agent",run,op,elapsed_ms,"browser operation rejected");
            anyhow::bail!("{error}");
        }
        if op!="snapshot" || elapsed_ms>=500 {
            tracing::debug!(target:"ventus::ai::agent",run,op,elapsed_ms,
                valid=!value.is_null(),exception=value.get("exceptionDetails").is_some(),
                "browser operation");
        }
        Ok(value)
    }

    async fn snapshot(&self, history: bool) -> anyhow::Result<AgentSnapshot> {
        Ok(serde_json::from_value(
            self.request(AgentOperation::Snapshot(history)).await?,
        )?)
    }

    async fn ready(&self) -> anyhow::Result<AgentSnapshot> {
        for _ in 0..200 {
            let page = self.snapshot(false).await?;
            if !page.loading {
                return Ok(page);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tracing::warn!(target:"ventus::ai::agent",run=agent_log::id(self.generation),"tab readiness timeout");
        anyhow::bail!("The target tab is still loading. Check the page before continuing.")
    }

    async fn protocol(
        &self,
        method: &'static str,
        params: AgentValue,
    ) -> anyhow::Result<AgentValue> {
        let call = self.request(AgentOperation::Protocol(method, params));
        let result = if self.outside.is_some() {
            // An alert or confirm box freezes the page until somebody answers it.
            tokio::pin!(call);
            loop {
                tokio::select! {
                    done = &mut call => break done?,
                    _ = tokio::time::sleep(Duration::from_millis(400)) => {
                        let open = self.request(AgentOperation::Dialog(None)).await?;
                        anyhow::ensure!(open.is_null(), "{DIALOG} Use handle_dialog. {open}");
                    }
                }
            }
        } else {
            call.await?
        };
        anyhow::ensure!(
            !result.is_null(),
            "The target page changed or became unavailable. Check the result before retrying."
        );
        Ok(result)
    }

    async fn page(
        &mut self,
        url: &str,
        action: &str,
        args: &AgentValue,
        commit: bool,
    ) -> anyhow::Result<AgentValue> {
        let write = matches!(action, "click_element" | "type_text" | "select_option");
        if self
            .context
            .as_ref()
            .is_none_or(|(previous, _)| previous != url)
        {
            if write {
                return Ok(agent_json!({"error":"Scan this page before acting."}));
            }
            let tree = self.protocol("Page.getFrameTree", agent_json!({})).await?;
            let world = self.protocol("Page.createIsolatedWorld", agent_json!({
                "frameId":tree["frameTree"]["frame"]["id"], "worldName":"Ventus browser agent"
            })).await?;
            let context = world["executionContextId"]
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("Unable to inspect this page."))?;
            self.context = Some((url.to_string(), context));
        }
        let scan = if commit {
            "commit".into()
        } else if self.outside.is_some() {
            // Part of every element id, so a short one saves the app a lot of reading.
            uuid_v4_simple()[..5].to_owned()
        } else {
            uuid_v4_simple()
        };
        let arguments = agent_json!([action, args, scan, url]);
        let expression = format!(
            "({})(...{})",
            include_str!("../ai/agent-page.js"),
            arguments
        );
        let reply = self
            .protocol(
                "Runtime.evaluate",
                agent_json!({
                    "contextId":self.context.as_ref().unwrap().1, "expression":expression,
                    "userGesture":false, "returnByValue":true, "timeout":3000
                }),
            )
            .await?;
        let value = &reply["result"]["value"];
        anyhow::ensure!(
            !value.is_null(),
            "Page changed during the action. Check its outcome before retrying."
        );
        Ok(value.clone())
    }

    // Only repeat observations. A write may have taken effect even if its reply was lost.
    async fn observe(&mut self, action: &str, args: &AgentValue) -> anyhow::Result<AgentValue> {
        let mut attempts = 0;
        let mut handoffs = 0;
        let mut loading_ticks = 0;
        loop {
            // A long-running subresource need not prevent a read. Writes still
            // require ready() and an approved, matching document and element.
            let page = self.snapshot(false).await?;
            if page.loading && loading_ticks < 40 {
                tokio::time::sleep(Duration::from_millis(150)).await;
                loading_ticks += 1;
                continue;
            }
            let url = page.page_url;
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Ok(agent_json!({"error":"Open a web page before reading it."}));
            }
            let observed = self.page(&url, action, args, false).await;
            let state = match &observed {
                Err(_) => "protocol_failure",
                Ok(v) if v["handoff"]=="login" => "login",
                Ok(v) if v["handoff"]=="verify" => "verification",
                Ok(v) if v["loading"]==true => "loading",
                Ok(v) => agent_log::result_kind(v),
            };
            tracing::debug!(target:"ventus::ai::agent",run=agent_log::id(self.generation),action,
                attempts,handoffs,loading_ticks,state,"page observation");
            match observed {
                Ok(value) if value["handoff"] == "verify" && attempts < 3 => {
                    // Allow transient browser checks to finish before requesting user help.
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    self.context = None;
                    attempts += 1;
                }
                Ok(value) if value["handoff"].is_string() => {
                    if handoffs >= 1 {
                        return Ok(agent_json!({"error":"The site still requires a manual check. Try another public source or explain what is blocked."}));
                    }
                    handoffs += 1;
                    let kind = &value["handoff"];
                    self.review(format!("Finish the site check in this tab: {url}"),
                        agent_json!({"kind":kind,"url":url})).await?;
                    self.context = None;
                    attempts = 0;
                    let next = self.ready().await?;
                    if url::Url::parse(&next.page_url)?.origin() != url::Url::parse(&url)?.origin() {
                        return Ok(agent_json!({"error":"The site changed during sign-in. Check the current URL and choose the intended tab again."}));
                    }
                    continue;
                }
                Ok(value) if action == "inspect_page" && attempts < 2
                    && self.seen.as_ref().is_none_or(|(known, _)| *known != url)
                    && value["text"].as_str().is_some_and(|s| s.len() < 120)
                    && value["links"].as_array().is_none_or(Vec::is_empty) => {
                    tokio::time::sleep(Duration::from_millis(500 << attempts)).await;
                    attempts += 1;
                }
                Ok(value) if value["loading"] != true && value["stale"] != true => return Ok(value),
                Err(error) if error.to_string().starts_with(DIALOG) || error.to_string() == BLOCKED => return Err(error),
                Err(_) if attempts >= 3 => return Ok(agent_json!({"error":"Could not inspect this document. Choose another public result. Do not retry any uncertain write."})),
                _ if attempts >= 3 => return Ok(agent_json!({"error":"Page still empty or changing. Check the current URL and try another relevant result. Do not repeat a submission."})),
                _ => {
                    self.context = None;
                    tokio::time::sleep(Duration::from_millis(300 << attempts)).await;
                    attempts += 1;
                }
            }
        }
    }

    async fn inspect(&mut self, detailed: bool, args: &AgentValue) -> anyhow::Result<AgentValue> {
        let action = if detailed { "read_page" } else { "inspect_page" };
        let full = agent_json!({"full":true});
        let args = if self.outside.is_some() && !detailed { &full } else { args };
        let mut page = self.observe(action, args).await?;
        if let Some(links) = page["links"].as_array_mut() {
            for link in links.iter_mut() {
                let Some(url) = link["url"].as_str() else {continue};
                if utils::url::is_chatgpt_sign_in_url(url) {
                    *link = AgentValue::Null;
                    continue;
                }
                let index = self.links.iter().position(|known|known==url).unwrap_or_else(||{
                    self.links.push(url.to_owned());
                    self.links.len()-1
                });
                link["ref"] = agent_json!(format!("link:{}",index+1));
            }
            links.retain(|l| !l.is_null());
        }
        Ok(page)
    }

    /// Moves the outside app's own pointer to where it acts next, so the user can follow along.
    async fn point(&mut self, url: &str, mut target: AgentValue) {
        let Some(name) = self.outside.as_ref().filter(|_| self.pointer) else {
            return;
        };
        target["name"] = agent_json!(name);
        if self.page(url, "cursor", &target, false).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(260)).await;
        }
    }

    async fn recover_control(&mut self, mut result: AgentValue) -> anyhow::Result<AgentValue> {
        if result["stale"] == true || result["handoff"].is_string() {
            result["controls"] = self.observe("get_page_interactive_elements",&AgentValue::Null).await?;
            result["error"] = "Page changed. No action taken. Recheck the goal and choose from the fresh controls for a new approval.".into();
        }
        Ok(result)
    }

    async fn read_text(&mut self) -> anyhow::Result<String> {
        let page = self.ready().await?;
        Ok(self
            .page(&page.page_url, "get_page_text", &AgentValue::Null, false)
            .await?
            .to_string())
    }

    async fn review(&mut self, details: String, prompt: AgentValue) -> anyhow::Result<()> {
        let run = agent_log::id(self.generation);
        let kind = match prompt["kind"].as_str().unwrap_or_default() {
            known @ ("login" | "verify" | "continue") => known,
            other => agent_log::tool(other),
        }.to_owned();
        // Signing in and human checks are for the user, never for an app.
        if self.free && !matches!(kind.as_str(), "login" | "verify" | "ask_user") {
            tracing::info!(target:"ventus::ai::agent",run,kind,"allowed for this session");
            return Ok(());
        }
        let started=Instant::now();
        tracing::info!(target:"ventus::ai::agent",run,kind,"approval requested");
        let allowed = self.request(AgentOperation::Review(details, prompt)).await?;
        self.free |= allowed == "all";
        let allowed = allowed == true || allowed == "all";
        tracing::info!(target:"ventus::ai::agent",run,kind,allowed,free=self.free,
            elapsed_ms=started.elapsed().as_millis() as u64,"approval resolved");
        anyhow::ensure!(allowed, DECLINED);
        Ok(())
    }

    async fn execute(&mut self, call: &ai::provider::ToolCall) -> anyhow::Result<AgentValue> {
        let name = call.function.name.as_str();
        let Ok(args) = serde_json::from_str::<AgentValue>(&call.function.arguments) else {
            return Ok(agent_json!({"error":"Malformed arguments. Supply one JSON object with the required fields."}));
        };
        if !args.is_object() {
            return Ok(agent_json!({"error":"Expected a JSON object."}));
        }
        let page = if matches!(name,"get_page_text"|"get_page_interactive_elements"|"list_tabs"|"get_current_url"|"navigate"|"new_tab") {
            self.snapshot(false).await?
        } else {
            self.ready().await?
        };
        let url = page.page_url;
        match name {
            "get_current_url" => {
                Ok(agent_json!({"url":url, "title":page.page_title,"tab_id":self.tab}))
            }
            "list_tabs" => Ok(agent_json!(page.tabs)),
            "switch_tab" => {
                let id = args["tab_id"].as_str().unwrap_or_default();
                let Some(target) = page.tabs.iter().find(|t| t["tab_id"] == id) else {
                    return Ok(agent_json!({"error":"Tab unavailable. List tabs again."}));
                };
                self.review(format!(
                    "Work in another tab\n{}\n{}",
                    target["title"], target["url"]
                ), agent_json!({"kind":name,"url":target["url"]}))
                .await?;
                self.request_on(id, AgentOperation::Activate(target["url"].as_str().unwrap_or_default().to_owned())).await?;
                self.tab = id.to_string();
                self.context = None;
                let next = self.ready().await?;
                anyhow::ensure!(
                    target["url"] == next.page_url
                        || target["url"] == utils::url::clean_tracking_url(&next.page_url),
                    "Target changed during approval."
                );
                Ok(agent_json!({"tab_id":id,"url":next.page_url}))
            }
            "search_history" => {
                let query = args["query"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if query.is_empty() {return Ok(agent_json!({"error":"A history search needs a query."}));}
                self.review(format!(
                    "Share matching history with the AI\nSearch for {query}"
                ), agent_json!({"kind":name,"query":query}))
                .await?;
                let matches: Vec<_> = self
                    .snapshot(true)
                    .await?
                    .history_items
                    .into_iter()
                    .filter(|item| item.to_string().to_lowercase().contains(&query))
                    .take(20)
                    .collect();
                Ok(agent_json!(matches))
            }
            "navigate" | "new_tab" => {
                let mut raw = args["url"].as_str().unwrap_or_default().trim();
                if let Some(reference) = raw.strip_prefix("link:") {
                    let Some(link) = reference.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| self.links.get(i)) else {
                        return Ok(agent_json!({"error":"Unknown link reference. Use an exact link:NUMBER from this task."}));
                    };
                    raw = link;
                }
                if name == "navigate" && raw.is_empty() {
                    return Ok(agent_json!({"error":"Provide a search query or web address."}));
                }
                let new_tab = name == "new_tab";
                let mut search = false;
                let destination = if new_tab && raw.is_empty() {
                    "neura://newtab".to_owned()
                } else {
                    let resolved = self.request(AgentOperation::Resolve(raw.into())).await?;
                    search = resolved["search"] == true;
                    let dest = resolved["url"].as_str().unwrap_or_default();
                    if !url::Url::parse(dest).is_ok_and(|parsed|
                        matches!(parsed.scheme(), "http" | "https") && parsed.username().is_empty()
                            && parsed.password().is_none()) || utils::url::is_chatgpt_sign_in_url(dest) {
                        return Ok(agent_json!({"error":"Choose a public web address."}));
                    }
                    dest.to_string()
                };
                self.review(format!(
                    "{}\nFrom {url}\nTo {destination}",
                    if new_tab { "Open new tab" } else { "Navigate" }
                ), agent_json!({"kind":name,"url":destination,"query":if search {raw} else {""}}))
                .await?;
                self.request(AgentOperation::Activate(url.clone())).await?;
                let result = self
                    .request(AgentOperation::Navigate {
                        url: destination.clone(),
                        new_tab,
                        from: url,
                    })
                    .await?;
                self.tab = result["tab_id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Navigation failed."))?
                    .into();
                self.context = None;
                tracing::debug!(target:"ventus::ai::agent",run=agent_log::id(self.generation),
                    search,new_tab,"navigation dispatched");
                if destination.starts_with("http") {
                    let mut observed = self.inspect(false,&AgentValue::Null).await?;
                    tracing::debug!(target:"ventus::ai::agent",run=agent_log::id(self.generation),
                        destination_changed=observed["url"].as_str().map(|url|url!=destination),
                        outcome=agent_log::result_kind(&observed),"navigation observed");
                    observed["search"] = agent_json!(search);
                    return Ok(observed);
                }
                Ok(result)
            }
            "go_back" | "go_forward" => {
                let back = name == "go_back";
                self.review(format!(
                    "Go {} in this tab\n{url}",
                    if back { "back" } else { "forward" }
                ), agent_json!({"kind":name,"url":url}))
                .await?;
                self.context = None;
                self.request(AgentOperation::Activate(url.clone())).await?;
                self.request(AgentOperation::History { back, from: url.clone() }).await?;
                for _ in 0..10 {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let next = self.snapshot(false).await?;
                    if next.loading || next.page_url != url {break;}
                }
                let mut page = self.inspect(false,&AgentValue::Null).await?;
                page["url_changed"] = agent_json!(page["url"].as_str().is_some_and(|next|next!=url));
                Ok(page)
            }
            "click_element" | "type_text" | "select_option" => {
                let preview = self.page(&url, name, &args, false).await?;
                let Some(review) = preview["review"].as_str() else {
                    return self.recover_control(preview).await;
                };
                let identity = (url.clone(),review.to_owned());
                if name=="click_element" && self.outside.is_none() && self.uncertain_clicks.contains(&identity) {
                    return Ok(agent_json!({"error":"A previous click has an uncertain outcome. Inspect the page or ask the user. Do not repeat it.","uncertain":true}));
                }
                self.review(format!("{url}\n{review}"), agent_json!({"kind":name,"url":url,"label":preview["label"],"destination":preview["destination"],"text":if name=="select_option" {&args["label"]} else {&args["text"]},"submit":preview["submit"]})).await?;
                self.request(AgentOperation::Activate(url.clone())).await?;
                self.point(&url, agent_json!({"element_id":args["element_id"],"press":true})).await;
                let result = self.page(&url, name, &args, true).await?;
                if name == "click_element" && result["dispatched"] == true {
                    // Only repeat observations. Never dispatch a click while waiting for its effect.
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let mut after = self.inspect(false,&AgentValue::Null).await?;
                    if after.get("error").is_none() && after["url"]==url && after["text"]==preview["baseline"]
                        && result["controlChanged"] != true && result["pageChanged"] != true {
                        tokio::time::sleep(Duration::from_millis(650)).await;
                        after = self.inspect(false,&AgentValue::Null).await?;
                    }
                    if after.get("error").is_some() {
                        self.uncertain_clicks.push(identity);
                        after["uncertain"] = agent_json!(true);
                        after["instruction"] = agent_json!("Do not repeat the click. Inspect the target tab.");
                        return Ok(after);
                    }
                    let changed = after["url"] != url || result["controlChanged"] == true
                        || result["pageChanged"] == true || after["text"] != preview["baseline"];
                    if !changed {self.uncertain_clicks.push(identity);}
                    after["dispatched"] = agent_json!(true);
                    after["change_observed"] = agent_json!(changed);
                    after["instruction"] = agent_json!("Check the actual result against the goal. Do not repeat an uncertain click.");
                    return Ok(after);
                }
                self.recover_control(result).await
            }
            "get_page_text" => {
                let mut page = self.inspect(true,&args).await?;
                for delay in [250,500,1000,1500] {
                    if page["no_match"] != true {break;}
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    page = self.inspect(true,&args).await?;
                }
                Ok(page)
            }
            "get_page_interactive_elements" => self.observe(name,&args).await,
            "scroll_page" => {
                self.page(&url, name, &args, false).await
            }
            #[cfg(windows)]
            "find_elements" | "fill_form" | "press_key" | "wait_for" => {
                outside_tools::run(self, name, &args).await
            }
            _ => Ok(agent_json!({"error":"Unknown browser tool."})),
        }
    }
}
