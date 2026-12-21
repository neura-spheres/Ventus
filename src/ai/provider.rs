use anyhow::Result;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiAttachmentKind {
    Image,
    Pdf,
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AiAttachment {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub kind: AiAttachmentKind,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl AiAttachment {
    pub fn text_block(&self) -> Option<String> {
        let text = self.text.as_deref()?.trim();
        if text.is_empty() {
            return None;
        }
        Some(format!(
            "<attachment name={:?} type={:?}>\n{}\n</attachment>",
            self.name, self.mime_type, text
        ))
    }

    pub fn data_url(&self) -> Option<String> {
        self.data_base64
            .as_ref()
            .map(|data| format!("data:{};base64,{}", self.mime_type, data))
    }
}

// ── Tool schemas (sent to AI to describe what it can call) ────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    #[serde(rename = "type")]
    pub tool_type: String,
    pub function: ToolFunction,
}

impl Tool {
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            tool_type: "function".to_string(),
            function: ToolFunction {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

// ── Tool calls (returned by the AI requesting a function call) ─────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    /// Raw JSON string with arguments
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-native assistant turn on the first call only. Preserve signed
    /// blocks in memory across tool rounds, never in saved chat history.
    #[serde(skip)]
    pub replay: Option<serde_json::Value>,
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: ToolCallFunction,
}

impl ToolCall {
    pub fn local(name: &str, args: &serde_json::Value) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            call_type: "function".into(),
            function: ToolCallFunction {
                name: name.into(),
                arguments: args
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| args.to_string()),
            },
            replay: None,
        }
    }
}

// ── Message ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AiAttachment>,
    /// Set on assistant messages that contain tool call requests
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// Set on Tool-role messages (the result of a tool call)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn replay(&self) -> Option<&serde_json::Value> {
        self.tool_calls.as_ref()?.first()?.replay.as_ref()
    }

    pub fn result_call<'a>(&self, history: &'a [Self]) -> Option<&'a ToolCall> {
        let id = self.tool_call_id.as_deref()?;
        history
            .iter()
            .rev()
            .filter_map(|m| m.tool_calls.as_ref())
            .flatten()
            .find(|call| call.id == id)
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
            attachments: Vec::new(),
            tool_calls: None,
            tool_call_id: None,
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            attachments: Vec::new(),
            tool_calls: None,
            tool_call_id: None,
        }
    }
    pub fn user_with_attachments(
        content: impl Into<String>,
        attachments: Vec<AiAttachment>,
    ) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            attachments,
            tool_calls: None,
            tool_call_id: None,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            attachments: Vec::new(),
            tool_calls: None,
            tool_call_id: None,
        }
    }
    /// Assistant message that requests tool calls (content may be empty)
    pub fn assistant_with_tool_calls(tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: String::new(),
            attachments: Vec::new(),
            tool_calls: Some(tool_calls),
            tool_call_id: None,
        }
    }
    /// Tool result message to be fed back to the AI
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Tool,
            content: content.into(),
            attachments: Vec::new(),
            tool_calls: None,
            tool_call_id: Some(call_id.into()),
        }
    }
}

// ── Request / Response ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional list of tools the model may call
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub content: String,
    pub model: String,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    /// Set when the model wants to call one or more tools instead of (or before) responding
    pub tool_calls: Option<Vec<ToolCall>>,
}

pub type ChatStream = Pin<Box<dyn Stream<Item = Result<String>> + Send>>;

// ── Provider trait ─────────────────────────────────────────────────────────────

#[async_trait::async_trait]
pub trait AiProvider: Send + Sync {
    fn provider_id(&self) -> &'static str;
    fn provider_name(&self) -> &'static str;
    fn supports_streaming(&self) -> bool;

    fn supports_native_pdf(&self) -> bool {
        false
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse>;
    async fn stream_chat(&self, request: ChatRequest) -> Result<ChatStream>;

    /// Try to answer using this provider's native web-search capability.
    ///
    /// Returns `Ok(Some(text))` if native search produced a grounded answer,
    /// `Ok(None)` if this provider doesn't support native search,
    /// `Err(…)` on an API error (caller should fall back to Wikipedia).
    async fn spotlight_chat(&self, _req: ChatRequest) -> Result<Option<String>> {
        Ok(None)
    }

    async fn test_connection(&self) -> Result<String> {
        let req = ChatRequest {
            messages: vec![ChatMessage::user("Say 'OK' in one word.")],
            model: "gpt-6.2-sol".to_string(),
            temperature: 0.0,
            max_tokens: 10,
            stream: false,
            reasoning_effort: None,
            tools: None,
        };
        let resp = self.chat(req).await?;
        Ok(format!(
            "Connected! Model responded: {}",
            resp.content.trim()
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ProviderType {
    OpenAi,
    Anthropic,
    Gemini,
    OpenRouter,
    Ollama,
    Custom,
}
