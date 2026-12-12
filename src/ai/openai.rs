use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};

use super::provider::*;

fn normalize_base_url(value: String, default_url: &str) -> String {
    let trimmed = value.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() {
        default_url.to_string()
    } else {
        trimmed
    }
}

pub struct OpenAiProvider {
    pub api_key: String,
    pub base_url: String,
    pub default_model: String,
    pub use_responses_api: bool,
    pub client: Client,
    plan_connection: Option<String>,
}

impl OpenAiProvider {
    pub fn openai(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::compatible(api_key, "https://api.openai.com/v1", model, false)
    }

    pub fn compatible(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
        use_responses_api: bool,
    ) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: normalize_base_url(base_url.into(), "https://api.openai.com/v1"),
            default_model: model.into(),
            use_responses_api,
            client: Client::new(),
            plan_connection: None,
        }
    }

    pub fn openrouter(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: "https://openrouter.ai/api/v1".to_string(),
            default_model: model.into(),
            use_responses_api: false,
            client: Client::new(),
            plan_connection: None,
        }
    }

    pub fn custom(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: normalize_base_url(base_url.into(), "https://api.openai.com/v1"),
            default_model: model.into(),
            use_responses_api: false,
            client: Client::new(),
            plan_connection: None,
        }
    }

    pub fn chatgpt_plan(connection: String, model: &str) -> Self {
        let mut provider = Self::compatible("", super::chatgpt::API, model, true);
        provider.plan_connection = Some(connection);
        provider
    }

    fn build_plan_body(&self, request: &ChatRequest) -> Value {
        let mut body = self.build_responses_body(request, true);
        body["store"] = json!(false);
        body["include"] = json!(["reasoning.encrypted_content"]);
        body.as_object_mut().unwrap().remove("max_output_tokens");
        if let Some(input) = body["input"].as_array_mut() {
            for item in input {
                if item["role"] == "system" {
                    item["role"] = json!("developer");
                }
                if item["type"] == "function_call" {
                    item["namespace"] = json!("ventus_browser");
                }
            }
        }
        if let Some(tools) = body.as_object_mut().unwrap().remove("tools") {
            if tools.as_array().is_some_and(|tools| !tools.is_empty()) {
                body["tools"] = json!([{
                    "type": "namespace",
                    "name": "ventus_browser",
                    "description": "Tools supported by Ventus for the current browser session.",
                    "tools": tools
                }]);
            }
        }
        body
    }

    async fn plan_events(
        &self,
        connection: &str,
        request: &ChatRequest,
    ) -> Result<impl futures_util::Stream<Item = Result<Value>> + use<>> {
        let token = super::chatgpt::token_for_model(connection, &request.model).await?;
        let body = self.build_plan_body(request);
        let response = super::chatgpt::client()?
            .post(format!("{}/responses", super::chatgpt::API))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?;
        if !response.status().is_success() {
            let error = super::chatgpt::request_error(response).await;
            super::chatgpt::record_plan_error(&token, &error);
            return Err(error);
        }
        Ok(Self::completed_response_events(response.bytes_stream()))
    }

    fn completed_response_events(
        chunks: impl futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
    ) -> impl futures_util::Stream<Item = Result<Value>> + Send {
        async_stream::try_stream! {
            futures_util::pin_mut!(chunks);
            let mut pending = Vec::new();
            while let Some(chunk) = chunks.next().await {
                pending.extend_from_slice(&chunk?);
                while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                    let val = Self::plan_event(&pending[..end])?;
                    pending.drain(..=end);
                    if let Some(event) = val {
                        let completed = event["type"] == "response.completed";
                        yield event;
                        if completed { return; }
                    }
                }
                if pending.len() > 8 * 1024 * 1024 { Err(anyhow!("ChatGPT returned an oversized stream event."))?; }
            }
            if let Some(event) = Self::plan_event(&pending)? {
                if event["type"] == "response.completed" {
                    yield event;
                    return;
                }
            }
            Err(anyhow!("ChatGPT stream ended before the response completed."))?;
        }
    }

    fn plan_event(line: &[u8]) -> Result<Option<Value>> {
        let line = std::str::from_utf8(line)?.trim();
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return Ok(None);
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(None);
        }
        let event: Value = serde_json::from_str(data)?;
        anyhow::ensure!(
            !matches!(
                event["type"].as_str(),
                Some("error" | "response.failed" | "response.incomplete")
            ),
            "ChatGPT could not complete this response."
        );
        Ok(Some(event))
    }

    fn should_use_max_completion_tokens(&self, model: &str) -> bool {
        let base = self.base_url.to_ascii_lowercase();
        let model = model.to_ascii_lowercase();
        base.contains("api.openai.com")
            || model.starts_with("gpt-5")
            || model.starts_with("gpt-6")
            || model.starts_with("o1")
            || model.starts_with("o3")
            || model.starts_with("o4")
    }

    fn is_reasoning_model(model: &str) -> bool {
        let model = model.to_ascii_lowercase();
        let model = model.strip_prefix("openai/").unwrap_or(&model);
        model.starts_with("gpt-5")
            || model.starts_with("gpt-6")
            || model.starts_with("o1")
            || model.starts_with("o3")
            || model.starts_with("o4")
    }

    fn apply_token_limit(&self, body: &mut Value, req: &ChatRequest) {
        if self.should_use_max_completion_tokens(&req.model) {
            body["max_completion_tokens"] = json!(req.max_tokens);
        } else {
            body["max_tokens"] = json!(req.max_tokens);
        }
    }

    fn force_max_completion_tokens(body: &mut Value, max_tokens: u32) {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("max_tokens");
            obj.insert("max_completion_tokens".to_string(), json!(max_tokens));
        }
    }

    fn wants_max_completion_tokens(error_text: &str) -> bool {
        let text = error_text.to_ascii_lowercase();
        text.contains("max_tokens")
            && text.contains("max_completion_tokens")
            && (text.contains("unsupported") || text.contains("invalid"))
    }

    fn api_reasoning_effort(effort: &str) -> Option<&'static str> {
        match effort.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "none" => None,
            "minimal" => Some("minimal"),
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" | "x-high" | "x_high" => Some("xhigh"),
            _ => None,
        }
    }

    fn is_openrouter(&self) -> bool {
        self.base_url.to_ascii_lowercase().contains("openrouter.ai")
    }

    fn chat_content(&self, message: &ChatMessage) -> Value {
        if message.attachments.is_empty() {
            return json!(message.content);
        }
        let mut content = Vec::new();
        for attachment in &message.attachments {
            match attachment.kind {
                AiAttachmentKind::Image => {
                    if let Some(url) = attachment.data_url() {
                        content.push(json!({
                            "type": "image_url",
                            "image_url": {"url": url}
                        }));
                    }
                }
                AiAttachmentKind::Pdf if self.is_openrouter() => {
                    if let Some(url) = attachment.data_url() {
                        content.push(json!({
                            "type": "file",
                            "file": {
                                "filename": attachment.name,
                                "file_data": url,
                            }
                        }));
                    }
                }
                AiAttachmentKind::Pdf | AiAttachmentKind::Text => {
                    if let Some(text) = attachment.text_block() {
                        content.push(json!({"type": "text", "text": text}));
                    }
                }
            }
        }
        if !message.content.trim().is_empty() {
            content.push(json!({"type": "text", "text": message.content}));
        }
        Value::Array(content)
    }

    fn responses_content(message: &ChatMessage) -> Value {
        if message.attachments.is_empty() {
            return json!(message.content);
        }
        let mut content = Vec::new();
        for attachment in &message.attachments {
            match attachment.kind {
                AiAttachmentKind::Image => {
                    if let Some(url) = attachment.data_url() {
                        content.push(json!({"type": "input_image", "image_url": url}));
                    }
                }
                AiAttachmentKind::Pdf => {
                    if let Some(url) = attachment.data_url() {
                        content.push(json!({
                            "type": "input_file",
                            "filename": attachment.name,
                            "file_data": url,
                        }));
                    }
                }
                AiAttachmentKind::Text => {
                    if let Some(text) = attachment.text_block() {
                        content.push(json!({"type": "input_text", "text": text}));
                    }
                }
            }
        }
        if !message.content.trim().is_empty() {
            content.push(json!({"type": "input_text", "text": message.content}));
        }
        Value::Array(content)
    }

    fn build_body(&self, req: &ChatRequest) -> Value {
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| {
                if let Some(turn) = m.replay() {
                    return turn.clone();
                }
                let role_str = match m.role {
                    ChatRole::System => "system",
                    ChatRole::User => "user",
                    ChatRole::Assistant => "assistant",
                    ChatRole::Tool => "tool",
                };
                let mut msg = json!({ "role": role_str });

                // Content: use null for assistant messages that only have tool_calls
                if m.role == ChatRole::Assistant && m.content.is_empty() && m.tool_calls.is_some() {
                    msg["content"] = Value::Null;
                } else {
                    msg["content"] = self.chat_content(m);
                }

                // Tool call request (assistant → model)
                if let Some(tcs) = &m.tool_calls {
                    msg["tool_calls"] = json!(tcs
                        .iter()
                        .map(|tc| json!({
                            "id": tc.id,
                            "type": tc.call_type,
                            "function": {
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                            }
                        }))
                        .collect::<Vec<_>>());
                }

                // Tool result (tool → model)
                if let Some(tcid) = &m.tool_call_id {
                    msg["tool_call_id"] = json!(tcid);
                }

                msg
            })
            .collect();

        let is_reasoning_model = self.should_use_max_completion_tokens(&req.model);
        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": req.stream,
        });
        if !is_reasoning_model {
            body["temperature"] = json!(req.temperature);
        }
        self.apply_token_limit(&mut body, req);

        if is_reasoning_model {
            if let Some(effort) = req
                .reasoning_effort
                .as_deref()
                .and_then(Self::api_reasoning_effort)
            {
                body["reasoning_effort"] = json!(effort);
            }
        }

        // Attach tool definitions when present
        if let Some(tools) = &req.tools {
            body["tools"] = json!(tools
                .iter()
                .map(|t| json!({
                    "type": "function",
                    "function": {
                        "name": t.function.name,
                        "description": t.function.description,
                        "parameters": t.function.parameters,
                    }
                }))
                .collect::<Vec<_>>());
        }

        body
    }

    fn build_responses_body(&self, req: &ChatRequest, stream: bool) -> Value {
        let mut input: Vec<Value> = Vec::new();
        for m in &req.messages {
            match m.role {
                ChatRole::System | ChatRole::User => {
                    let role_str = if m.role == ChatRole::System {
                        "system"
                    } else {
                        "user"
                    };
                    input.push(json!({
                        "role": role_str,
                        "content": Self::responses_content(m),
                    }));
                }
                ChatRole::Assistant => {
                    if let Some(Value::Array(items)) = m.replay() {
                        input.extend(items.iter().cloned());
                        continue;
                    }
                    // If the assistant message has tool_calls, emit function_call items
                    if let Some(tcs) = &m.tool_calls {
                        for tc in tcs {
                            input.push(json!({
                                "type": "function_call",
                                "call_id": tc.id,
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                            }));
                        }
                    }
                    // If the assistant also has text content, emit it as a message
                    if !m.content.is_empty() {
                        input.push(json!({
                            "role": "assistant",
                            "content": m.content,
                        }));
                    }
                }
                ChatRole::Tool => {
                    // Convert tool-role messages to function_call_output items
                    if let Some(call_id) = &m.tool_call_id {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": m.content,
                        }));
                    }
                }
            }
        }

        let mut body = json!({
            "model": req.model,
            "input": input,
            "max_output_tokens": req.max_tokens,
            "stream": stream,
        });

        let effort = req
            .reasoning_effort
            .as_deref()
            .and_then(Self::api_reasoning_effort);
        if effort.is_some() || Self::is_reasoning_model(&req.model) {
            let mut reasoning = json!({ "summary": "auto" });
            if let Some(effort) = effort {
                reasoning["effort"] = json!(effort);
            }
            body["reasoning"] = reasoning;
        }

        // Attach tool definitions when present
        if let Some(tools) = &req.tools {
            body["tools"] = json!(tools
                .iter()
                .map(|t| json!({
                    "type": "function",
                    "strict": false,
                    "name": t.function.name,
                    "description": t.function.description,
                    "parameters": t.function.parameters,
                }))
                .collect::<Vec<_>>());
        }

        body
    }

    fn should_use_responses_api(&self, req: &ChatRequest) -> bool {
        self.use_responses_api
            || (self.base_url == super::chatgpt::API && req.model.starts_with("gpt-6"))
    }

    fn parse_responses_text(data: &Value) -> String {
        let mut reasoning = String::new();
        if let Some(items) = data["output"].as_array() {
            for item in items {
                if item["type"].as_str() != Some("reasoning") {
                    continue;
                }
                if let Some(summary) = item["summary"].as_array() {
                    for block in summary {
                        if let Some(text) = block["text"]
                            .as_str()
                            .or_else(|| block["summary_text"].as_str())
                        {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                if !reasoning.is_empty() {
                                    reasoning.push_str("\n\n");
                                }
                                if trimmed.len() <= 80 && !trimmed.contains('\n') {
                                    reasoning.push_str(&format!("**{}**", trimmed));
                                } else {
                                    reasoning.push_str(trimmed);
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut out = String::new();
        if !reasoning.trim().is_empty() {
            out.push_str("<thinking>\n");
            out.push_str(reasoning.trim());
            out.push_str("\n</thinking>\n");
        }

        out.push_str(&Self::parse_responses_output_text(data));
        out
    }

    fn parse_responses_output_text(data: &Value) -> String {
        if let Some(text) = data["output_text"].as_str() {
            return text.to_string();
        }

        let mut out = String::new();
        if let Some(items) = data["output"].as_array() {
            for item in items {
                if let Some(content) = item["content"].as_array() {
                    for block in content {
                        if let Some(text) = block["text"].as_str() {
                            out.push_str(text);
                        } else if let Some(text) = block["refusal"].as_str() {
                            out.push_str(text);
                        }
                    }
                }
            }
        }
        out
    }

    fn close_thinking_if_open(thinking_open: &mut bool, content: &mut String) {
        if *thinking_open {
            content.push_str("</thinking>\n");
            *thinking_open = false;
        }
    }

    fn response_event_payload<'a>(event: &'a Value) -> &'a Value {
        event.get("response").unwrap_or(event)
    }

    fn string_delta(event: &Value) -> Option<&str> {
        event["delta"]
            .as_str()
            .or_else(|| event["text"].as_str())
            .or_else(|| event["summary"].as_str())
            .or_else(|| event["content"].as_str())
    }

    fn parse_responses_stream_event(
        event: &Value,
        thinking_open: &mut bool,
        emitted_output: &mut bool,
    ) -> String {
        let event_type = event["type"].as_str().unwrap_or("");
        let mut content = String::new();

        match event_type {
            "response.output_text.delta" | "response.refusal.delta" => {
                Self::close_thinking_if_open(thinking_open, &mut content);
                if let Some(delta) = Self::string_delta(event) {
                    *emitted_output = true;
                    content.push_str(delta);
                }
            }
            "response.completed" => {
                Self::close_thinking_if_open(thinking_open, &mut content);
                if !*emitted_output {
                    let final_text =
                        Self::parse_responses_output_text(Self::response_event_payload(event));
                    if !final_text.trim().is_empty() {
                        *emitted_output = true;
                        content.push_str(&final_text);
                    }
                }
            }
            _ if event_type.contains("reasoning") && event_type.ends_with(".delta") => {
                if let Some(delta) = Self::string_delta(event) {
                    if !*thinking_open {
                        content.push_str("<thinking>\n");
                        *thinking_open = true;
                    }
                    content.push_str(delta);
                }
            }
            _ if *thinking_open
                && (event_type.contains("reasoning") && event_type.ends_with(".done")
                    || event_type == "response.completed") =>
            {
                Self::close_thinking_if_open(thinking_open, &mut content);
            }
            _ => {}
        }

        content
    }

    fn parse_chat_completion_stream_event(event: &Value, thinking_open: &mut bool) -> String {
        let mut content = String::new();
        let choice = &event["choices"][0];
        let delta = &choice["delta"];
        let reasoning_delta = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str());

        if let Some(delta) = reasoning_delta {
            if !*thinking_open {
                content.push_str("<thinking>\n");
                *thinking_open = true;
            }
            content.push_str(delta);
        } else if let Some(delta) = delta["content"]
            .as_str()
            .or_else(|| delta["refusal"].as_str())
        {
            Self::close_thinking_if_open(thinking_open, &mut content);
            content.push_str(delta);
        } else if choice["finish_reason"].is_string() {
            Self::close_thinking_if_open(thinking_open, &mut content);
        }

        content
    }

    /// Parse function_call items from a Responses API output array.
    fn parse_responses_tool_calls(data: &Value) -> Option<Vec<ToolCall>> {
        let items = data["output"].as_array()?;
        let mut tcs: Vec<ToolCall> = items
            .iter()
            .filter(|item| item["type"].as_str() == Some("function_call"))
            .filter_map(|item| {
                let call_id = item["call_id"].as_str()?.to_string();
                let name = item["name"].as_str()?.to_string();
                let args = item["arguments"].as_str().unwrap_or("{}").to_string();
                Some(ToolCall {
                    replay: None,
                    id: call_id,
                    call_type: "function".to_string(),
                    function: ToolCallFunction {
                        name,
                        arguments: args,
                    },
                })
            })
            .collect();
        tcs.first_mut()?.replay = Some(Value::Array(items.clone()));
        Some(tcs)
    }

    fn parse_tool_calls(data: &Value) -> Option<Vec<ToolCall>> {
        let arr = data["choices"][0]["message"]["tool_calls"].as_array()?;
        let mut tcs: Vec<ToolCall> = arr
            .iter()
            .filter_map(|tc| {
                let id = tc["id"].as_str()?.to_string();
                let name = tc["function"]["name"].as_str()?.to_string();
                let args = &tc["function"]["arguments"];
                let args = args
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| args.to_string());
                Some(ToolCall {
                    replay: None,
                    id,
                    call_type: "function".to_string(),
                    function: ToolCallFunction {
                        name,
                        arguments: args,
                    },
                })
            })
            .collect();
        let message = &data["choices"][0]["message"];
        let mut replay = json!({"role":"assistant","content":message["content"],"tool_calls":arr});
        for key in ["reasoning_details", "reasoning_content", "reasoning"] {
            if let Some(value) = message.get(key) {
                replay[key] = value.clone();
            }
        }
        tcs.first_mut()?.replay = Some(replay);
        Some(tcs)
    }
}

#[cfg(test)]
mod attachment_tests {
    use super::*;
    #[test]
    fn completions_and_responses_retain_tool_context() {
        let msg = json!({"role":"assistant","content":"Checking","reasoning_details":[{"data":"signed"}],"tool_calls":[{"type":"function","id":"abc","function":{"name":"navigate","arguments":"{}"}}]});
        let calls =
            OpenAiProvider::parse_tool_calls(&json!({"choices":[{"message":msg}]})).unwrap();
        let request = crate::ai::agent_task::follow_up(calls);
        for provider in [
            OpenAiProvider::openai("", ""),
            OpenAiProvider::openrouter("", ""),
        ] {
            let body = provider.build_body(&request);
            assert_eq!(body["messages"][1], msg);
            assert_eq!(body["messages"][2]["tool_call_id"], "abc");
        }
        let output = json!([{"type":"reasoning","encrypted_content":"signed","summary":[]},{"type":"function_call","call_id":"abc","name":"navigate","arguments":"{}"}]);
        let calls = OpenAiProvider::parse_responses_tool_calls(&json!({"output":output})).unwrap();
        let request = crate::ai::agent_task::follow_up(calls);
        let body = OpenAiProvider::chatgpt_plan("test".into(), "").build_plan_body(&request);
        assert_eq!(body["input"][1], output[0]);
        assert_eq!(body["input"][2]["namespace"], "ventus_browser");
        assert_eq!(body["input"][3]["call_id"], "abc");
    }

    fn pdf() -> AiAttachment {
        AiAttachment {
            id: "pdf".into(),
            name: "report.pdf".into(),
            mime_type: "application/pdf".into(),
            kind: AiAttachmentKind::Pdf,
            size: 3,
            data_base64: Some("YWJj".into()),
            text: Some("fallback".into()),
        }
    }

    #[test]
    fn responses_use_input_file() {
        let message = ChatMessage::user_with_attachments("Read", vec![pdf()]);
        let content = OpenAiProvider::responses_content(&message);
        assert_eq!(content[0]["type"], "input_file");
        assert_eq!(content[0]["filename"], "report.pdf");
    }

    #[test]
    fn plan_responses_use_stateless_streaming_and_namespace_tools() {
        let provider = OpenAiProvider::chatgpt_plan("test".into(), "gpt-6.2-sol");
        let request = ChatRequest {
            messages: vec![ChatMessage::system("Use local tools when needed.")],
            model: "gpt-6.2-sol".into(),
            temperature: 0.5,
            max_tokens: 2048,
            stream: false,
            reasoning_effort: None,
            tools: Some(crate::ai::browser_tools::browser_tool_definitions()),
        };
        let body = provider.build_plan_body(&request);
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert!(body.get("max_output_tokens").is_none());
        assert!(body.get("temperature").is_none());
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["tools"][0]["type"], "namespace");
        assert_eq!(body["tools"][0]["tools"][0]["type"], "function");
    }

    #[tokio::test]
    async fn plan_stream_requires_completion_and_keeps_split_utf8() {
        let payload = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"café\"}\r\ndata: {\"type\":\"response.completed\"}";
        let split = payload.find('é').unwrap() + 1;
        let input = payload.as_bytes();
        let chunks = vec![
            Ok(bytes::Bytes::copy_from_slice(&input[..split])),
            Ok(bytes::Bytes::copy_from_slice(&input[split..])),
        ];
        let stream = OpenAiProvider::completed_response_events(futures_util::stream::iter(chunks));
        futures_util::pin_mut!(stream);
        assert_eq!(stream.next().await.unwrap().unwrap()["delta"], "café");
        assert_eq!(
            stream.next().await.unwrap().unwrap()["type"],
            "response.completed"
        );
        assert!(stream.next().await.is_none());

        let truncated = OpenAiProvider::completed_response_events(futures_util::stream::empty());
        futures_util::pin_mut!(truncated);
        assert!(truncated.next().await.unwrap().is_err());
    }

    #[test]
    fn openrouter_uses_file_content() {
        let provider = OpenAiProvider::openrouter("key", "model");
        let message = ChatMessage::user_with_attachments("Read", vec![pdf()]);
        let content = provider.chat_content(&message);
        assert_eq!(content[0]["type"], "file");
        assert_eq!(content[0]["file"]["filename"], "report.pdf");
    }
}

#[async_trait::async_trait]
impl AiProvider for OpenAiProvider {
    fn provider_id(&self) -> &'static str {
        if self.plan_connection.is_some() {
            "chatgpt"
        } else {
            "openai"
        }
    }
    fn provider_name(&self) -> &'static str {
        if self.plan_connection.is_some() {
            "ChatGPT plan"
        } else {
            "OpenAI"
        }
    }
    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_native_pdf(&self) -> bool {
        self.use_responses_api
            || self.is_openrouter()
            || (self.base_url == super::chatgpt::API && self.default_model.starts_with("gpt-6"))
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse> {
        if let Some(connection) = &self.plan_connection {
            let events = self.plan_events(connection, &request).await?;
            futures_util::pin_mut!(events);
            while let Some(event) = events.next().await {
                let event = event?;
                if event["type"] == "response.completed" {
                    let data = &event["response"];
                    return Ok(ChatResponse {
                        content: Self::parse_responses_text(data),
                        model: data["model"].as_str().unwrap_or(&request.model).to_string(),
                        prompt_tokens: data["usage"]["input_tokens"].as_u64().map(|n| n as u32),
                        completion_tokens: data["usage"]["output_tokens"]
                            .as_u64()
                            .map(|n| n as u32),
                        tool_calls: Self::parse_responses_tool_calls(data),
                    });
                }
            }
            return Err(anyhow!(
                "ChatGPT stream ended before the response completed."
            ));
        }
        if self.should_use_responses_api(&request) {
            let body = self.build_responses_body(&request, false);
            let resp = self
                .client
                .post(format!("{}/responses", self.base_url))
                .bearer_auth(&self.api_key)
                .json(&body)
                .send()
                .await?;

            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                return Err(anyhow!("Responses API error {}: {}", status, text));
            }

            let data: Value = resp.json().await?;
            let content = Self::parse_responses_text(&data);
            let model = data["model"].as_str().unwrap_or(&request.model).to_string();
            let prompt_tokens = data["usage"]["input_tokens"].as_u64().map(|n| n as u32);
            let completion_tokens = data["usage"]["output_tokens"].as_u64().map(|n| n as u32);
            let tool_calls = Self::parse_responses_tool_calls(&data);

            return Ok(ChatResponse {
                content,
                model,
                prompt_tokens,
                completion_tokens,
                tool_calls,
            });
        }

        let mut body = self.build_body(&request);
        body["stream"] = json!(false);

        let mut resp = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if body.get("max_tokens").is_some() && Self::wants_max_completion_tokens(&text) {
                Self::force_max_completion_tokens(&mut body, request.max_tokens);
                resp = self
                    .client
                    .post(format!("{}/chat/completions", self.base_url))
                    .bearer_auth(&self.api_key)
                    .json(&body)
                    .send()
                    .await?;
                if resp.status().is_success() {
                    let data: Value = resp.json().await?;
                    let mut content = String::new();
                    let reasoning = data["choices"][0]["message"]["reasoning_content"]
                        .as_str()
                        .or_else(|| data["choices"][0]["message"]["reasoning"].as_str());
                    if let Some(reasoning) = reasoning {
                        if !reasoning.trim().is_empty() {
                            content.push_str("<thinking>\n");
                            content.push_str(reasoning.trim());
                            content.push_str("\n</thinking>\n");
                        }
                    }
                    if let Some(text) = data["choices"][0]["message"]["content"].as_str() {
                        content.push_str(text);
                    }
                    let model = data["model"].as_str().unwrap_or(&request.model).to_string();
                    let prompt_tokens = data["usage"]["prompt_tokens"].as_u64().map(|n| n as u32);
                    let completion_tokens = data["usage"]["completion_tokens"]
                        .as_u64()
                        .map(|n| n as u32);
                    let tool_calls = Self::parse_tool_calls(&data);

                    return Ok(ChatResponse {
                        content,
                        model,
                        prompt_tokens,
                        completion_tokens,
                        tool_calls,
                    });
                }
                let retry_status = resp.status();
                let retry_text = resp.text().await.unwrap_or_default();
                return Err(anyhow!("API error {}: {}", retry_status, retry_text));
            }
            return Err(anyhow!("API error {}: {}", status, text));
        }

        let data: Value = resp.json().await?;
        let mut content = String::new();
        let reasoning = data["choices"][0]["message"]["reasoning_content"]
            .as_str()
            .or_else(|| data["choices"][0]["message"]["reasoning"].as_str());
        if let Some(reasoning) = reasoning {
            if !reasoning.trim().is_empty() {
                content.push_str("<thinking>\n");
                content.push_str(reasoning.trim());
                content.push_str("\n</thinking>\n");
            }
        }
        if let Some(text) = data["choices"][0]["message"]["content"].as_str() {
            content.push_str(text);
        }
        let model = data["model"].as_str().unwrap_or(&request.model).to_string();
        let prompt_tokens = data["usage"]["prompt_tokens"].as_u64().map(|n| n as u32);
        let completion_tokens = data["usage"]["completion_tokens"]
            .as_u64()
            .map(|n| n as u32);
        let tool_calls = Self::parse_tool_calls(&data);

        Ok(ChatResponse {
            content,
            model,
            prompt_tokens,
            completion_tokens,
            tool_calls,
        })
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ChatStream> {
        if let Some(connection) = &self.plan_connection {
            let events = self.plan_events(connection, &request).await?;
            return Ok(Box::pin(async_stream::try_stream! {
                futures_util::pin_mut!(events);
                let mut thinking_open = false;
                let mut emitted = false;
                while let Some(event) = events.next().await {
                    let content = Self::parse_responses_stream_event(&event?, &mut thinking_open, &mut emitted);
                    if !content.is_empty() { yield content; }
                }
                if thinking_open { yield "</thinking>\n".into(); }
            }));
        }
        if self.should_use_responses_api(&request) {
            let body = self.build_responses_body(&request, true);
            let resp = self
                .client
                .post(format!("{}/responses", self.base_url))
                .bearer_auth(&self.api_key)
                .json(&body)
                .send()
                .await?;

            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                return Err(anyhow!("Responses API error {}: {}", status, text));
            }

            let mut byte_stream = resp.bytes_stream();
            let stream = async_stream::try_stream! {
                let mut buffer = String::new();
                let mut thinking_open = false;
                let mut emitted_output = false;

                while let Some(chunk) = byte_stream.next().await {
                    let bytes = chunk?;
                    let text = std::str::from_utf8(&bytes).unwrap_or("");
                    buffer.push_str(text);

                    while let Some(line_end) = buffer.find('\n') {
                        let line = buffer[..line_end].trim_end_matches('\r').trim().to_string();
                        buffer.drain(..=line_end);
                        if line.is_empty() {
                            continue;
                        }
                        let Some(data) = line.strip_prefix("data:").map(str::trim_start) else {
                            continue;
                        };
                        if data == "[DONE]" {
                            if thinking_open {
                                yield "</thinking>\n".to_string();
                            }
                            return;
                        }
                        let val = serde_json::from_str::<Value>(data)?;
                        if val["type"].as_str() == Some("error") {
                            Err(anyhow!("Responses API stream error: {}", val))?;
                        }
                        let content = Self::parse_responses_stream_event(
                            &val,
                            &mut thinking_open,
                            &mut emitted_output,
                        );
                        if !content.is_empty() {
                            yield content;
                        }
                    }
                }

                let tail = buffer.trim();
                if let Some(data) = tail.strip_prefix("data:").map(str::trim_start) {
                    if !data.is_empty() && data != "[DONE]" {
                        let val = serde_json::from_str::<Value>(data)?;
                        if val["type"].as_str() == Some("error") {
                            Err(anyhow!("Responses API stream error: {}", val))?;
                        }
                        let content = Self::parse_responses_stream_event(
                            &val,
                            &mut thinking_open,
                            &mut emitted_output,
                        );
                        if !content.is_empty() {
                            yield content;
                        }
                    }
                }
                if thinking_open {
                    yield "</thinking>\n".to_string();
                }
            };

            return Ok(Box::pin(stream));
        }

        let mut body = self.build_body(&request);
        body["stream"] = json!(true);

        let mut resp = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if body.get("max_tokens").is_some() && Self::wants_max_completion_tokens(&text) {
                Self::force_max_completion_tokens(&mut body, request.max_tokens);
                resp = self
                    .client
                    .post(format!("{}/chat/completions", self.base_url))
                    .bearer_auth(&self.api_key)
                    .json(&body)
                    .send()
                    .await?;
                if resp.status().is_success() {
                    return Self::chat_completion_stream(resp).await;
                }
                let retry_status = resp.status();
                let retry_text = resp.text().await.unwrap_or_default();
                return Err(anyhow!("API error {}: {}", retry_status, retry_text));
            }
            return Err(anyhow!("API error {}: {}", status, text));
        }

        Self::chat_completion_stream(resp).await
    }
}

impl OpenAiProvider {
    async fn chat_completion_stream(resp: reqwest::Response) -> Result<ChatStream> {
        let mut byte_stream = resp.bytes_stream();
        let stream = async_stream::try_stream! {
            let mut buffer = String::new();
            let mut thinking_open = false;

            while let Some(chunk) = byte_stream.next().await {
                let bytes = chunk?;
                let text = std::str::from_utf8(&bytes).unwrap_or("");
                buffer.push_str(text);

                while let Some(line_end) = buffer.find('\n') {
                    let line = buffer[..line_end].trim_end_matches('\r').trim().to_string();
                    buffer.drain(..=line_end);
                    if line.is_empty() {
                        continue;
                    }
                    let Some(data) = line.strip_prefix("data:").map(str::trim_start) else {
                        continue;
                    };
                    if data == "[DONE]" {
                        if thinking_open {
                            yield "</thinking>\n".to_string();
                        }
                        return;
                    }
                    let val = serde_json::from_str::<Value>(data)?;
                    if val["error"].is_object() {
                        Err(anyhow!("API stream error: {}", val["error"]))?;
                    }
                    let content = Self::parse_chat_completion_stream_event(&val, &mut thinking_open);
                    if !content.is_empty() {
                        yield content;
                    }
                }
            }

            let tail = buffer.trim();
            if let Some(data) = tail.strip_prefix("data:").map(str::trim_start) {
                if !data.is_empty() && data != "[DONE]" {
                    let val = serde_json::from_str::<Value>(data)?;
                    if val["error"].is_object() {
                        Err(anyhow!("API stream error: {}", val["error"]))?;
                    }
                    let content = Self::parse_chat_completion_stream_event(&val, &mut thinking_open);
                    if !content.is_empty() {
                        yield content;
                    }
                }
            }
            if thinking_open {
                yield "</thinking>\n".to_string();
            }
        };

        Ok(Box::pin(stream))
    }
}
