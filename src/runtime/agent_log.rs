//! Metadata only. Never log a request, page, approval payload or provider error verbatim.
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

static BUSY: AtomicUsize = AtomicUsize::new(0);

/// Marks the built-in assistant as working, so outside apps wait until it is done.
pub(super) struct Busy(usize);

impl Busy {
    pub fn new(generation: usize) -> Self {
        BUSY.store(generation, Ordering::SeqCst);
        Self(generation)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        // A newer run may already have taken over.
        let _ = BUSY.compare_exchange(self.0, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

pub(super) fn busy(generation: usize) -> bool {
    generation != 0 && BUSY.load(Ordering::SeqCst) == generation
}

pub(super) fn id(generation: usize) -> u64 {
    (u64::from(std::process::id()) << 32) | u64::from(generation as u32)
}

pub(super) struct Run {
    pub id: u64,
    pub rounds: usize,
    pub tools: usize,
    pub failures: usize,
    pub outcome: &'static str,
    started: Instant,
    _busy: Busy,
}

impl Run {
    pub fn set_outcome(&mut self, outcome: &'static str) {
        self.outcome = outcome;
    }

    pub fn new(generation: usize) -> Self {
        Self {
            id: id(generation),
            rounds: 0,
            tools: 0,
            failures: 0,
            outcome: "interrupted",
            started: Instant::now(),
            _busy: Busy::new(generation),
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        tracing::info!(target:"ventus::ai::agent", run=self.id, outcome=self.outcome,
            rounds=self.rounds, tools=self.tools, tool_failures=self.failures,
            elapsed_ms=self.started.elapsed().as_millis() as u64, "run finished");
    }
}

pub(super) fn tool(name: &str) -> &str {
    match name {
        "navigate"
        | "new_tab"
        | "get_current_url"
        | "list_tabs"
        | "switch_tab"
        | "search_history"
        | "get_page_text"
        | "get_page_interactive_elements"
        | "scroll_page"
        | "go_back"
        | "go_forward"
        | "click_element"
        | "type_text"
        | "select_option"
        | "fill_form"
        | "find_elements"
        | "press_key"
        | "wait_for"
        | "run_steps"
        | "outside" => name,
        #[cfg(windows)]
        _ if super::outside_tools::NAMES.contains(&name) => name,
        _ => "unknown",
    }
}

pub(super) fn provider_error(error: &anyhow::Error) -> (&'static str, Option<u16>) {
    if let Some(e) = error.downcast_ref::<reqwest::Error>() {
        let kind = if e.is_timeout() {
            "timeout"
        } else if e.is_connect() {
            "connection"
        } else if e.is_decode() {
            "decode"
        } else {
            "transport"
        };
        return (kind, e.status().map(|s| s.as_u16()));
    }
    // Some compatible providers wrap their HTTP status and body in anyhow.
    // Only accept the numeric status immediately after the adapter's prefix.
    let message = error.to_string();
    let status = message
        .split_once("error ")
        .and_then(|(_, rest)| rest.split([' ', ':']).next())
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|n| (400..600).contains(n));
    let kind = match status {
        Some(401 | 403) => "access",
        Some(429) => "rate_limit",
        Some(500..=599) => "upstream",
        _ if crate::ai::agent_task::tools_rejected(&message) => "tools_rejected",
        Some(_) => "request",
        _ => "provider",
    };
    (kind, status)
}

pub(super) fn result_kind(value: &Value) -> &'static str {
    if value["uncertain"] == true {
        return "uncertain";
    }
    if value["stale"] == true {
        return "stale";
    }
    if value["no_match"] == true {
        return "no_match";
    }
    if let Some(error) = value["error"].as_str() {
        return match error {
            e if e.starts_with("Malformed") || e.starts_with("Expected a JSON") => {
                "invalid_arguments"
            }
            e if e.starts_with("Unknown link") => "unknown_link",
            e if e.starts_with("Unknown browser") => "unknown_tool",
            e if e.starts_with("This page is unavailable") => "unavailable",
            e if e.starts_with("Page still empty") => "loading",
            e if e.starts_with("Could not inspect") => "inspection_failed",
            _ => "tool_error",
        };
    }
    if value["change_observed"] == false {
        return "unchanged";
    }
    if value["verified"] == true {
        return "verified";
    }
    if value["search"] == true {
        return "search_results";
    }
    if value["text"].is_string() {
        return "page";
    }
    if value.as_array().is_some_and(Vec::is_empty) {
        return "empty_list";
    }
    "ok"
}

pub(super) fn tool_result(run: &mut Run, name: &str, value: &Value, elapsed_ms: u64) {
    let outcome = result_kind(value);
    if value.get("error").is_some() || value["uncertain"] == true {
        run.failures += 1;
    }
    tracing::info!(target:"ventus::ai::agent",run=run.id,round=run.rounds,sequence=run.tools,
        tool=tool(name),outcome, elapsed_ms, items=value.as_array().map(Vec::len),
        text_bytes=value["text"].as_str().map(str::len),links=value["links"].as_array().map(Vec::len),
        headings=value["headings"].as_array().map(Vec::len),frames=value["frames"].as_u64(),
        next_offset=value["next_offset"].as_u64(),changed=value["change_observed"].as_bool(),
        "tool result");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diagnostics_use_closed_categories_for_untrusted_strings() {
        assert_eq!(tool("navigate?secret"), "unknown");
        assert_eq!(result_kind(&json!({"error":"secret"})), "tool_error");
        assert_eq!(
            result_kind(&json!({"uncertain":true,"error":"secret"})),
            "uncertain"
        );
        assert_eq!(result_kind(&json!([{"text":"secret"}])), "ok");
        for (code, kind) in [(401, "access"), (429, "rate_limit"), (503, "upstream")] {
            let error = anyhow::anyhow!("API error {code} reason: secret");
            assert_eq!(provider_error(&error), (kind, Some(code)));
        }
    }
}
