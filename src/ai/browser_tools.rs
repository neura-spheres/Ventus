use super::provider::Tool;
use serde_json::{json, Value};

pub fn browser_tool_definitions() -> Vec<Tool> {
    vec![
        // Read tools
        Tool::function(
            "get_page_text",
            "Read the rendered document, headings and ranked links. Use find to locate a phrase or offset with next_offset to read more of a long document. Frame contents may be missing.",
            json!({
                "type":"object",
                "properties":{
                    "find":{"type":"string","description":"Optional literal phrase, case insensitive"},
                    "offset":{"type":"integer","description":"Optional nonnegative character offset within the full document"}
                }
            }),
        ),
        Tool::function(
            "select_option",
            "Choose one enabled option on a native single-select control. Scan first and use the exact option label.",
            json!({"type":"object","properties":{
                "element_id":{"type":"string"},
                "label":{"type":"string"}
            },"required":["element_id","label"]}),
        ),
        Tool::function(
            "get_page_interactive_elements",
            "Scan visible controls in the target viewport. Use the latest element_id for clicks and typing. Scroll and rescan for more.",
            json!({
                "type": "object",
                "properties": {},
                "required": []
            }),
        ),
        Tool::function(
            "click_element",
            "Click an interactive element on the page. Call get_page_interactive_elements first to obtain element IDs.",
            json!({
                "type": "object",
                "properties": {
                    "element_id": {
                        "type": "string",
                        "description": "The element_id returned by get_page_interactive_elements"
                    }
                },
                "required": ["element_id"]
            }),
        ),
        Tool::function(
            "type_text",
            "Type text into an input field or textarea. Call get_page_interactive_elements first to obtain element IDs.",
            json!({
                "type": "object",
                "properties": {
                    "element_id": {
                        "type": "string",
                        "description": "The element_id of the input element"
                    },
                    "text": {
                        "type": "string",
                        "description": "Text to type into the field"
                    }
                },
                "required": ["element_id", "text"]
            }),
        ),
        Tool::function(
            "scroll_page",
            "Scroll the current page.",
            json!({
                "type": "object",
                "properties": {
                    "direction": {
                        "type": "string",
                        "enum": ["up", "down", "top", "bottom"],
                        "description": "Scroll direction. 'top'/'bottom' jump to page start/end."
                    },
                    "amount": {
                        "type": "integer",
                        "description": "Pixels to scroll for 'up'/'down'. Default: 400.",
                        "default": 400
                    }
                },
                "required": ["direction"]
            }),
        ),
        // Navigation tools
        Tool::function(
            "navigate",
            "Open a short public search query, full web URL or link reference (e.g. link:3) in the visible tab. Returns loaded page text, headings and ranked links. Open links by reference to avoid guessing URLs.",
            json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Search terms, full web URL, or a link:NUMBER reference from a prior observation"
                    }
                },
                "required": ["url"]
            }),
        ),
        Tool::function(
            "go_back",
            "Go back to the previous page in the current tab's history.",
            json!({"type": "object", "properties": {}, "required": []}),
        ),
        Tool::function(
            "go_forward",
            "Go forward in the current tab's history.",
            json!({"type": "object", "properties": {}, "required": []}),
        ),
        Tool::function(
            "new_tab",
            "Open a new browser tab, optionally navigating to a URL.",
            json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Optional URL to open in the new tab"
                    }
                },
                "required": []
            }),
        ),
        // Tab / state tools
        Tool::function(
            "list_tabs",
            "List all open tabs in the current workspace.",
            json!({"type": "object", "properties": {}, "required": []}),
        ),
        Tool::function(
            "switch_tab",
            "Show another open tab in the foreground and use it for subsequent actions.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": {
                        "type": "string",
                        "description": "The tab_id from list_tabs"
                    }
                },
                "required": ["tab_id"]
            }),
        ),
        Tool::function(
            "get_current_url",
            "Get the URL and title of the agent’s target tab.",
            json!({"type": "object", "properties": {}, "required": []}),
        ),
        Tool::function(
            "search_history",
            "Search the browser history for previously visited pages.",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Text to search for in URLs and page titles"
                    }
                },
                "required": ["query"]
            }),
        ),
        // Handled in runtime/outside_tools.rs, like the tools only outside apps have.
        Tool::function(
            "find_elements",
            "Find controls anywhere on the page by their words, scroll to the best match and return element ids for click_element, type_text and fill_form. Use this when a control is not on screen.",
            json!({"type":"object","properties":{
                "query":{"type":"string","description":"Words on or near the control, such as 'add to cart'"}
            },"required":["query"]}),
        ),
        Tool::function(
            "fill_form",
            "Fill several fields in one step. Give each field its element_id and either text or, for a dropdown, the exact option label. It does not submit.",
            json!({"type":"object","properties":{"fields":{"type":"array","maxItems":30,"items":{
                "type":"object","properties":{
                    "element_id":{"type":"string"},
                    "text":{"type":"string"},
                    "option":{"type":"string"}
                },"required":["element_id"]}}},"required":["fields"]}),
        ),
        Tool::function(
            "press_key",
            "Press a key, as on a keyboard. Names: Enter, Tab, Escape, Backspace, Delete, Space, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Home, End, PageUp, PageDown, or one letter or digit. Combine with Control, Shift or Alt, such as Control+Enter.",
            json!({"type":"object","properties":{
                "key":{"type":"string"},
                "element_id":{"type":"string","description":"Optional control to focus first"},
                "times":{"type":"integer","description":"Repeat, 1 to 50"}
            },"required":["key"]}),
        ),
        Tool::function(
            "wait_for",
            "Wait until some text appears on the page, or is gone. Use it while results load or a task runs.",
            json!({"type":"object","properties":{
                "text":{"type":"string"},
                "gone":{"type":"boolean","description":"Wait until the text is gone instead"},
                "seconds":{"type":"integer","description":"Longest wait, 1 to 25. Default 10."}
            },"required":["text"]}),
        ),
    ]
}

pub fn tool_call_label(name: &str, args_json: &str) -> String {
    let args: Value = serde_json::from_str(args_json).unwrap_or(json!({}));
    match name {
        "get_page_text" => "Reading page text…".to_string(),
        "get_page_interactive_elements" => "Scanning interactive elements…".to_string(),
        "click_element" => format!(
            "Clicking element {}…",
            args["element_id"].as_str().unwrap_or("?")
        ),
        "type_text" => "Preparing field entry…".into(),
        "select_option" => "Reviewing a selection…".into(),
        "find_elements" => "Looking for a control…".into(),
        "fill_form" => "Preparing the form…".into(),
        "press_key" => "Preparing a key press…".into(),
        "wait_for" => "Waiting for the page…".into(),
        "scroll_page" => format!("Scrolling {}…", args["direction"].as_str().unwrap_or("?")),
        "navigate" => match args["url"].as_str().unwrap_or("?") {
            // The assistant's own number for a link says nothing to a person.
            url if url.starts_with("link:") => "Opening a link…".into(),
            url => format!("Navigating to {url}…"),
        },
        "go_back" => "Going back…".to_string(),
        "go_forward" => "Going forward…".to_string(),
        "new_tab" => format!(
            "Opening new tab{}…",
            args["url"]
                .as_str()
                .filter(|url| !url.is_empty() && !url.starts_with("link:"))
                .map(|u| format!(" → {}", u))
                .unwrap_or_default()
        ),
        "list_tabs" => "Listing tabs…".to_string(),
        "switch_tab" => "Switching to another tab…".to_string(),
        "get_current_url" => "Getting current URL…".to_string(),
        "search_history" => format!(
            "Searching history for '{}'...",
            args["query"].as_str().unwrap_or("?")
        ),
        other => format!("{}…", other),
    }
}
