use serde_json::{json as agent_json, Value as AgentValue};

#[derive(Debug, Clone)]
pub(crate) struct AgentRequest {
    id: String,
    generation: usize,
    tab: String,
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
    Protocol(&'static str, AgentValue),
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
    pending: PendingAiTools,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    // A context is scoped to the main frame of one document and carries the last scan.
    context: Option<(String, i64)>,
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
            pending,
            proxy,
            context: None,
        }
    }

    async fn request(&self, operation: AgentOperation) -> anyhow::Result<AgentValue> {
        let id = uuid_v4_simple();
        let request = AgentRequest {
            id: id.clone(),
            tab: self.tab.clone(),
            generation: self.generation,
            operation,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        if self
            .proxy
            .send_event(AppEvent::AgentRequest(request))
            .is_err()
        {
            self.pending.lock().unwrap().remove(&id);
            anyhow::bail!("Browser closed.");
        }
        let reply = tokio::time::timeout(Duration::from_secs(600), rx).await;
        self.pending.lock().unwrap().remove(&id);
        let text = reply.map_err(|_| anyhow::anyhow!("Browser task expired."))??;
        let value: AgentValue = serde_json::from_str(&text)?;
        if let Some(error) = value["agent_error"].as_str() {
            anyhow::bail!("{error}");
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
        anyhow::bail!("The target tab is still loading. Check the page before continuing.")
    }

    async fn protocol(
        &self,
        method: &'static str,
        params: AgentValue,
    ) -> anyhow::Result<AgentValue> {
        let result = self
            .request(AgentOperation::Protocol(method, params))
            .await?;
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
        let write = matches!(action, "click_element" | "type_text");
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
    async fn observe(&mut self, action: &str) -> anyhow::Result<AgentValue> {
        let mut attempts = 0;
        loop {
            let page = self.ready().await?;
            let url = page.page_url;
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Ok(agent_json!({"error":"Open a web page before reading it."}));
            }
            let observed = self.page(&url, action, &AgentValue::Null, false).await;
            match observed {
                Ok(value) if value["handoff"].is_string() => {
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
                Ok(value) if value["loading"] != true && value["stale"] != true => return Ok(value),
                Err(error) if attempts >= 3 => return Err(error),
                _ if attempts >= 3 => return Ok(agent_json!({"error":"Page still empty or changing. Check the current URL and try another relevant result. Do not repeat a submission."})),
                _ => {
                    self.context = None;
                    tokio::time::sleep(Duration::from_millis(300 << attempts)).await;
                    attempts += 1;
                }
            }
        }
    }

    async fn recover_control(&mut self, mut result: AgentValue) -> anyhow::Result<AgentValue> {
        if result["stale"] == true || result["handoff"].is_string() {
            result["controls"] = self.observe("get_page_interactive_elements").await?;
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

    async fn review(&self, details: String, prompt: AgentValue) -> anyhow::Result<()> {
        let allowed = self.request(AgentOperation::Review(details, prompt)).await?;
        anyhow::ensure!(allowed == true, "Action declined. Browser task stopped.");
        Ok(())
    }

    async fn execute(&mut self, call: &ai::provider::ToolCall) -> anyhow::Result<AgentValue> {
        let name = call.function.name.as_str();
        let args: AgentValue = serde_json::from_str(&call.function.arguments)?;
        let page = self.ready().await?;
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
                self.tab = id.to_string();
                self.context = None;
                self.request(AgentOperation::Activate(target["url"].as_str().unwrap_or_default().to_owned())).await?;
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
                anyhow::ensure!(!query.is_empty(), "A history search needs a query.");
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
                let raw = args["url"].as_str().unwrap_or_default();
                let new_tab = name == "new_tab";
                let destination = if new_tab && raw.is_empty() {
                    "neura://newtab".to_owned()
                } else {
                    let resolved = self.request(AgentOperation::Resolve(raw.into())).await?;
                    let dest = resolved.as_str().unwrap_or_default();
                    let parsed = url::Url::parse(dest)?;
                    anyhow::ensure!(
                        matches!(parsed.scheme(), "http" | "https")
                            && parsed.username().is_empty()
                            && parsed.password().is_none(),
                        "Choose a web address."
                    );
                    dest.to_string()
                };
                self.review(format!(
                    "{}\nFrom {url}\nTo {destination}",
                    if new_tab { "Open new tab" } else { "Navigate" }
                ), agent_json!({"kind":name,"url":destination,"query":if raw.contains(' ') && !raw.contains("://") {raw} else {""}}))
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
                if destination.starts_with("http") {
                    let status = self.observe("check_page").await?;
                    if status["error"].is_string() {
                        return Ok(agent_json!({"navigation":result,"status":status}));
                    }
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
                self.request(AgentOperation::History { back, from: url })
                    .await
            }
            "click_element" | "type_text" => {
                let preview = self.page(&url, name, &args, false).await?;
                let Some(review) = preview["review"].as_str() else {
                    return self.recover_control(preview).await;
                };
                self.review(format!("{url}\n{review}"), agent_json!({"kind":name,"url":url,"label":preview["label"],"destination":preview["destination"],"text":args["text"],"submit":preview["submit"]})).await?;
                self.request(AgentOperation::Activate(url.clone())).await?;
                let result = self.page(&url, name, &args, true).await?;
                if name == "click_element" && result["dispatched"] == true {
                    // Give redirects a chance to start, then look for a login or verification wall.
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let status = self.observe("check_page").await?;
                    if status["error"].is_string() {
                        return Ok(agent_json!({"action":result,"status":status,"instruction":"Check the outcome. Do not repeat this click."}));
                    }
                }
                self.recover_control(result).await
            }
            "get_page_text" | "get_page_interactive_elements" => self.observe(name).await,
            "scroll_page" => {
                self.page(&url, name, &args, false).await
            }
            _ => Ok(agent_json!({"error":"Unknown browser tool."})),
        }
    }
}
