//! Extra tools for outside AI apps, on top of the ones the built-in assistant has. They use the
//! same `BrowserAgent`, so the target tab, page checks and prompts are the same too.
use super::*;
use crate::ai::provider::Tool;
use serde_json::{json, Value};

pub(super) const NAMES: [&str; 16] = [
    "screenshot",
    "mouse",
    "reload_page",
    "close_tab",
    "list_workspaces",
    "switch_workspace",
    "search_bookmarks",
    "add_bookmark",
    "list_downloads",
    "type_keys",
    "get_page_html",
    "read_console",
    "list_requests",
    "upload_file",
    "handle_dialog",
    "ask_user",
];
/// Wide enough to read, small enough for a model.
const SHOT_WIDTH: f64 = 1280.0;
/// Base64 length. `ventus-cli` reads messages of up to 1 MiB.
const SHOT_MAX: usize = 900_000;
const MAX_FIELDS: usize = 30;
const MAX_UPLOAD: u64 = 100 * 1024 * 1024;

pub(super) fn definitions() -> Vec<Tool> {
    let none = || json!({"type":"object","properties":{}});
    let point = |what: &str| json!({"type":"number","description":what});
    vec![
        Tool::function(
            "screenshot",
            "Take a picture of what the tab shows now. Use it for layout, images, charts, maps and canvases. For text, get_page_text is faster and complete. To see small details, give a part of the last screenshot to enlarge.",
            json!({"type":"object","properties":{
                "x":point("Left edge of the part to enlarge"),
                "y":point("Top edge of the part"),
                "width":point("Width of the part"),
                "height":point("Height of the part")}}),
        ),
        Tool::function(
            "mouse",
            "Use the mouse at a point of the latest full screenshot. For things without an element id, such as maps, canvases, sliders and embedded frames, to open a menu by hovering or with a right click, or to scroll one part of a page.",
            json!({"type":"object","properties":{
                "action":{"type":"string","enum":["click","double_click","triple_click","right_click","hover","drag","scroll"]},
                "x":point("Pixels from the left of the screenshot"),
                "y":point("Pixels from the top of the screenshot"),
                "to_x":point("Where a drag ends"),
                "to_y":point("Where a drag ends"),
                "scroll_x":point("Pixels to scroll right, negative for left"),
                "scroll_y":point("Pixels to scroll down, negative for up")
            },"required":["action","x","y"]}),
        ),
        Tool::function(
            "type_keys",
            "Type text where the text cursor is, as on a keyboard. For editors without an element id, such as online documents, sheets and embedded frames. Click the place first. For normal fields use type_text or fill_form.",
            json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
        ),
        Tool::function(
            "get_page_html",
            "Read the HTML code of the page, or of one part of it. Secrets, form values that are private and inline scripts are left out. For what the page says, get_page_text is shorter.",
            json!({"type":"object","properties":{
                "selector":{"type":"string","description":"CSS selector of the part to read"},
                "element_id":{"type":"string","description":"Or an element id from a scan"},
                "offset":{"type":"integer","description":"next_offset from the previous part"}}}),
        ),
        Tool::function(
            "read_console",
            "Read the messages and errors in the page's developer console.",
            none(),
        ),
        Tool::function(
            "list_requests",
            "List what the page loaded: address, type, status, time and size. Use it to find failed or slow requests.",
            json!({"type":"object","properties":{"query":{"type":"string","description":"Only requests with this in the address, type or status"}}}),
        ),
        Tool::function(
            "upload_file",
            "Put a file from this PC into the page's file field. Use this instead of clicking an upload button, which would open a Windows dialog.",
            json!({"type":"object","properties":{
                "path":{"type":"string","description":"Full path, such as C:\\Users\\me\\Documents\\cv.pdf"},
                "element_id":{"type":"string","description":"The upload button or field, if the page has several"}
            },"required":["path"]}),
        ),
        Tool::function(
            "ask_user",
            "Ask the user to do something only a person can: sign in, solve a check, enter a code or card, or choose between accounts. Waits until they press Continue in Ventus.",
            json!({"type":"object","properties":{"reason":{"type":"string","description":"What they should do, in one short sentence"}},"required":["reason"]}),
        ),
        Tool::function(
            "handle_dialog",
            "Answer a message box of the page: alert, confirm or prompt.",
            json!({"type":"object","properties":{
                "accept":{"type":"boolean","description":"true for OK, false for Cancel"},
                "text":{"type":"string","description":"What to type into a prompt"}
            },"required":["accept"]}),
        ),
        Tool::function("reload_page", "Load the current page again.", none()),
        Tool::function(
            "close_tab",
            "Close a tab from list_tabs.",
            json!({"type":"object","properties":{"tab_id":{"type":"string"}},"required":["tab_id"]}),
        ),
        Tool::function(
            "list_workspaces",
            "List the user's workspaces. Each one has its own tabs, and list_tabs shows the open one.",
            none(),
        ),
        Tool::function(
            "switch_workspace",
            "Open another workspace and continue in its current tab.",
            json!({"type":"object","properties":{"workspace_id":{"type":"string"}},"required":["workspace_id"]}),
        ),
        Tool::function(
            "search_bookmarks",
            "Search the user's bookmarks by title or address. An empty query lists them.",
            json!({"type":"object","properties":{"query":{"type":"string"}}}),
        ),
        Tool::function("add_bookmark", "Bookmark the current page.", none()),
        Tool::function(
            "list_downloads",
            "List recent downloads with their progress and where they were saved.",
            none(),
        ),
    ]
}

pub(super) async fn run(
    agent: &mut BrowserAgent,
    name: &str,
    args: &Value,
) -> anyhow::Result<Value> {
    match name {
        "screenshot" => screenshot(agent, args).await,
        "get_page_html" | "list_requests" => agent.observe(name, args).await,
        "read_console" => {
            // The same check as for reading: a web page that is not a sign-in page.
            let page = agent.observe("check_page", &Value::Null).await?;
            if page.get("error").is_some() {
                return Ok(page);
            }
            agent.request(AgentOperation::Console).await
        }
        "type_keys" => type_keys(agent, args).await,
        "upload_file" => upload_file(agent, args).await,
        "handle_dialog" => {
            let open = agent.request(AgentOperation::Dialog(None)).await?;
            let Some(accept) = args["accept"].as_bool() else {
                return Ok(json!({"error":"Say whether to accept."}));
            };
            if open.is_null() {
                return Ok(json!({"error":"The page has no message box open."}));
            }
            let answer = if accept { "OK" } else { "Cancel" };
            let prompt = json!({"kind":name,"label":open["message"],"text":answer});
            agent
                .review(format!("{answer}\n{}", open["message"]), prompt)
                .await?;
            let typed = args["text"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(2000)
                .collect();
            agent
                .request(AgentOperation::Dialog(Some((accept, typed))))
                .await?;
            after(agent).await
        }
        "find_elements" => {
            if text(args, "query").is_empty() {
                return Ok(json!({"error":"Say which words to look for."}));
            }
            agent.observe(name, args).await
        }
        "fill_form" => fill_form(agent, args).await,
        "press_key" => press_key(agent, args).await,
        "mouse" => mouse(agent, args).await,
        "wait_for" => wait_for(agent, args).await,
        "reload_page" | "add_bookmark" => {
            let url = agent.snapshot(false).await?.page_url;
            if !url.starts_with("http") {
                return Ok(json!({"error":"Open a web page first."}));
            }
            agent
                .review(format!("{name}\n{url}"), json!({"kind":name,"url":url}))
                .await?;
            agent.request(AgentOperation::Activate(url)).await?;
            if name == "add_bookmark" {
                command(agent, ChromeCommand::BookmarkAdd).await?;
                return Ok(json!({"bookmarked":true}));
            }
            command(agent, ChromeCommand::Reload).await?;
            agent.context = None;
            after(agent).await
        }
        "close_tab" => {
            let page = agent.snapshot(false).await?;
            let id = text(args, "tab_id");
            let Some(target) = page.tabs.iter().find(|tab| tab["tab_id"] == id) else {
                return Ok(json!({"error":"Tab unavailable. List tabs again."}));
            };
            let details = format!("Close a tab\n{}\n{}", target["title"], target["url"]);
            let prompt = json!({"kind":name,"url":target["url"],"label":target["title"]});
            agent.review(details, prompt).await?;
            command(agent, ChromeCommand::CloseTab { id: id.into() }).await?;
            Ok(json!({"closed":id}))
        }
        "list_workspaces" => agent.request(AgentOperation::List("workspaces")).await,
        "switch_workspace" => {
            let list = agent.request(AgentOperation::List("workspaces")).await?;
            let id = text(args, "workspace_id");
            let known = list.as_array().into_iter().flatten();
            let Some(target) = known.into_iter().find(|w| w["workspace_id"] == id) else {
                return Ok(json!({"error":"Unknown workspace. List workspaces again."}));
            };
            let details = format!("Open workspace {}", target["name"]);
            let prompt = json!({"kind":name,"label":target["name"]});
            agent.review(details, prompt).await?;
            let shown = command(agent, ChromeCommand::SwitchWorkspace { id: id.into() }).await?;
            agent.tab = shown["tab_id"].as_str().unwrap_or_default().into();
            agent.context = None;
            let page = agent.ready().await?;
            Ok(json!({"tab_id":agent.tab,"url":page.page_url,"tabs":page.tabs}))
        }
        "search_bookmarks" | "list_downloads" => {
            let query = text(args, "query").to_lowercase();
            let what = if name == "list_downloads" {
                "downloads"
            } else {
                "bookmarks"
            };
            let details = format!("Share your {what} with the AI app\nSearch for {query}");
            let prompt = json!({"kind":name,"query":query});
            agent.review(details, prompt).await?;
            let list = agent.request(AgentOperation::List(what)).await?;
            let found = list.as_array().into_iter().flatten();
            Ok(found
                .filter(|item| item.to_string().to_lowercase().contains(&query))
                .take(50)
                .cloned()
                .collect())
        }
        "ask_user" => {
            let reason: String = text(args, "reason").chars().take(300).collect();
            if reason.is_empty() {
                return Ok(json!({"error":"Say what you need the user to do."}));
            }
            let prompt = json!({"kind":name,"label":agent.outside,"text":reason});
            agent
                .review(format!("The app needs you:\n{reason}"), prompt)
                .await?;
            agent.context = None;
            after(agent).await
        }
        _ => Ok(json!({"error":"Unknown browser tool."})),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().unwrap_or_default().trim()
}

/// Tools that take an element id also take the words on the control instead. This fills in the id.
/// `Some` is the answer when the words do not point at exactly one control.
pub(super) async fn locate(
    agent: &mut BrowserAgent,
    name: &str,
    args: &mut Value,
) -> anyhow::Result<Option<Value>> {
    // `find` means something else for get_page_text.
    if name == "get_page_text" {
        return Ok(None);
    }
    if let Some(fields) = args.get_mut("fields").and_then(Value::as_array_mut) {
        for field in fields.iter_mut().take(MAX_FIELDS) {
            if let Some(answer) = locate_one(agent, field).await? {
                return Ok(Some(answer));
            }
        }
        return Ok(None);
    }
    locate_one(agent, args).await
}

async fn locate_one(agent: &mut BrowserAgent, args: &mut Value) -> anyhow::Result<Option<Value>> {
    let words = text(args, "find").to_owned();
    if words.is_empty() || args["element_id"].is_string() {
        return Ok(None);
    }
    let found = agent
        .observe("find_elements", &json!({"query":words}))
        .await?;
    if found.get("error").is_some() {
        return Ok(Some(found));
    }
    match only_match(&words, found.as_array().map_or(&[], Vec::as_slice)) {
        Some(id) => {
            args["element_id"] = id.clone();
            Ok(None)
        }
        None => Ok(Some(
            json!({"error":"These words do not name exactly one control. Pick an element_id.",
            "controls":shorten(found, &mut agent.seen)}),
        )),
    }
}

/// The one control that says exactly this, or else the only one that contains all the words.
fn only_match<'a>(words: &str, found: &'a [Value]) -> Option<&'a Value> {
    let words = words.to_lowercase();
    let label = |item: &Value| item["text"].as_str().unwrap_or_default().to_lowercase();
    let single = |matches: Vec<&'a Value>| match matches.as_slice() {
        [one] => Some(&one["element_id"]),
        _ => None,
    };
    let exact: Vec<_> = found.iter().filter(|item| label(item) == words).collect();
    if !exact.is_empty() {
        return single(exact);
    }
    let holds = |item: &&Value| {
        words
            .split_whitespace()
            .all(|word| label(item).contains(word))
    };
    single(found.iter().filter(holds).collect())
}

/// Leaves out what an app does not need to read again. After an action on the same page only the
/// lines that changed are sent.
pub(super) fn shorten(mut value: Value, seen: &mut Option<(String, String)>) -> Value {
    if let Some(items) = value.as_array_mut() {
        for item in items.iter_mut().filter_map(Value::as_object_mut) {
            if !item.contains_key("element_id") {
                continue;
            }
            let (kind, label) = (item["type"].clone(), item["text"].clone());
            item.retain(|key, value| {
                !(value == ""
                    || (key == "role" && *value == kind)
                    || (key == "context" && *value == label))
            });
        }
        return value;
    }
    let Some(page) = value.as_object_mut() else {
        return value;
    };
    let Some(Value::String(full)) = page.remove("full") else {
        return value;
    };
    let url = page["url"].as_str().unwrap_or_default().to_owned();
    if let Some((_, before)) = seen.as_ref().filter(|(known, _)| *known == url) {
        let only_in = |a: &str, b: &str| -> Vec<String> {
            let known: std::collections::HashSet<&str> = b.lines().map(str::trim).collect();
            let lines = a.lines().map(str::trim);
            lines
                .filter(|line| !line.is_empty() && !known.contains(line))
                .map(str::to_owned)
                .collect()
        };
        let (added, removed) = (only_in(&full, before), only_in(before, &full));
        let size: usize = added.iter().chain(&removed).map(String::len).sum();
        if size <= 3000 && size * 2 <= full.len() + 200 {
            for key in [
                "text",
                "headings",
                "links",
                "offset",
                "next_offset",
                "frames",
            ] {
                page.remove(key);
            }
            page.insert("text_added".into(), json!(added));
            page.insert("text_removed".into(), json!(removed));
        }
    }
    *seen = Some((url, full));
    value
}

async fn command(agent: &BrowserAgent, command: ChromeCommand) -> anyhow::Result<Value> {
    agent.request(AgentOperation::Command(command)).await
}

/// The page once an action had a moment to take effect.
async fn after(agent: &mut BrowserAgent) -> anyhow::Result<Value> {
    tokio::time::sleep(Duration::from_millis(350)).await;
    let mut page = agent.inspect(false, &Value::Null).await?;
    page["instruction"] = json!("Check that this is the result you wanted before going on.");
    Ok(page)
}

async fn screenshot(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    use base64::Engine;
    let view = agent.observe("view", &Value::Null).await?;
    let (Some(width), Some(height)) = (view["width"].as_f64(), view["height"].as_f64()) else {
        return Ok(view);
    };
    let ratio = view["ratio"].as_f64().unwrap_or(1.0).max(0.1);
    let number = |key: &str| args[key].as_f64();
    let part = number("x")
        .zip(number("y"))
        .zip(number("width").zip(number("height")));
    let (left, top) = (
        view["x"].as_f64().unwrap_or(0.0),
        view["y"].as_f64().unwrap_or(0.0),
    );
    let (clip, scale) = match (part, agent.shot) {
        (Some(_), None) => {
            return Ok(json!({"error":"Take a full screenshot first."}));
        }
        (Some(((x, y), (w, h))), Some((shot, page))) => {
            let css = page / shot;
            let (x, y) = (
                (x * css).clamp(0.0, width - 1.0),
                (y * css).clamp(0.0, height - 1.0),
            );
            let (w, h) = (
                (w * css).clamp(1.0, width - x),
                (h * css).clamp(1.0, height - y),
            );
            ((left + x, top + y, w, h), (SHOT_WIDTH / w).min(4.0))
        }
        (None, _) => ((left, top, width, height), (SHOT_WIDTH / width).min(1.0)),
    };
    let scale = scale / ratio;
    for quality in [75, 50, 25] {
        let shot = agent
            .protocol(
                "Page.captureScreenshot",
                json!({"format":"jpeg","quality":quality,"clip":{
                    "x":clip.0,"y":clip.1,"width":clip.2,"height":clip.3,"scale":scale}}),
            )
            .await?;
        let data = shot["data"].as_str().unwrap_or_default();
        if data.is_empty() || data.len() > SHOT_MAX {
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()?
            .into_dimensions()?;
        // Mouse points always belong to the full picture.
        if part.is_none() {
            agent.shot = Some((f64::from(w), width));
        }
        return Ok(json!({"image":data,"width":w,"height":h,"url":view["url"]}));
    }
    Ok(json!({"error":"Could not take a picture of this page."}))
}

async fn wait_for(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    let (find, gone) = (text(args, "text"), args["gone"] == true);
    if find.is_empty() {
        return Ok(json!({"error":"Say which text to wait for."}));
    }
    let seconds = args["seconds"].as_u64().unwrap_or(10).clamp(1, 25);
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        let page = agent.observe("read_page", &json!({"find":find})).await?;
        let missing = page["no_match"] == true;
        if missing == gone && (missing || page.get("error").is_none()) {
            return Ok(json!({"done":true,"url":page["url"],"text":page["text"]}));
        }
        if Instant::now() >= until {
            let state = if gone { "still there" } else { "not there" };
            return Ok(json!({"error":format!("After {seconds} seconds the text is {state}.")}));
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

/// Shows the user one action on the page, then checks that nothing moved before it happens.
async fn approve(
    agent: &mut BrowserAgent,
    kind: &str,
    action: &str,
    args: &Value,
) -> anyhow::Result<Value> {
    let url = agent.ready().await?.page_url;
    let preview = agent.page(&url, action, args, false).await?;
    let Some(review) = preview["review"].as_str() else {
        return agent.recover_control(preview).await;
    };
    let prompt = json!({"kind":kind,"url":url,"label":preview["label"],"text":args["name"],
        "frame":preview["frame"],"destination":preview["destination"]});
    if args["name"] != "scroll" {
        agent.review(format!("{url}\n{review}"), prompt).await?;
    }
    agent.request(AgentOperation::Activate(url.clone())).await?;
    let press = args["name"]
        .as_str()
        .is_some_and(|name| name.ends_with("click"));
    let target = json!({"x":args["x"],"y":args["y"],"element_id":args["element_id"],"press":press});
    agent.point(&url, target).await;
    let ready = agent.page(&url, action, args, true).await?;
    agent.recover_control(ready).await
}

async fn mouse(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    let Some((shot, width)) = agent.shot else {
        return Ok(json!({"error":"Take a screenshot first. Points are pixels in that picture."}));
    };
    let action = text(args, "action");
    const ACTIONS: [&str; 7] = [
        "click",
        "double_click",
        "triple_click",
        "right_click",
        "hover",
        "drag",
        "scroll",
    ];
    if !ACTIONS.contains(&action) {
        return Ok(json!({"error":"Unknown mouse action."}));
    }
    let css = |key: &str| args[key].as_f64().map(|v| v * width / shot);
    let (Some(x), Some(y)) = (css("x"), css("y")) else {
        return Ok(json!({"error":"Give x and y."}));
    };
    let to = css("to_x").zip(css("to_y"));
    if action == "drag" && to.is_none() {
        return Ok(json!({"error":"Give to_x and to_y for a drag."}));
    }
    let (to_x, to_y) = to.unwrap_or((x, y));
    let point = json!({"name":action,"x":x,"y":y,"to_x":to_x,"to_y":to_y,"width":width});
    let ready = approve(agent, "mouse", "mouse", &point).await?;
    if ready["ready"] != true {
        return Ok(ready);
    }
    let (button, held) = if action == "right_click" {
        ("right", 2)
    } else {
        ("left", 1)
    };
    let send = |kind: &str, x: f64, y: f64, buttons: u8, count: u8| {
        json!({"type":kind,"x":x,"y":y,"buttons":buttons,"clickCount":count,
            "button":if kind == "mouseMoved" && buttons == 0 {"none"} else {button}})
    };
    const EVENT: &str = "Input.dispatchMouseEvent";
    agent
        .protocol(EVENT, send("mouseMoved", x, y, 0, 0))
        .await?;
    match action {
        "hover" => {}
        "scroll" => {
            let by = |key: &str| args[key].as_f64().map(|v| v.clamp(-5000.0, 5000.0));
            let (dx, dy) = (by("scroll_x"), by("scroll_y"));
            let dy = dy.unwrap_or(if dx.is_some() { 0.0 } else { 500.0 });
            agent
                .protocol(
                    EVENT,
                    json!({"type":"mouseWheel","x":x,"y":y,"deltaX":dx.unwrap_or(0.0),"deltaY":dy}),
                )
                .await?;
        }
        "drag" => {
            // Without this a draggable element would start a real Windows drag and block.
            let hold = |on: bool| json!({"enabled":on});
            agent
                .protocol("Input.setInterceptDrags", hold(true))
                .await?;
            let dragged = async {
                agent
                    .protocol(EVENT, send("mousePressed", x, y, 1, 1))
                    .await?;
                for step in 1..=10 {
                    let part = f64::from(step) / 10.0;
                    let (x, y) = (x + (to_x - x) * part, y + (to_y - y) * part);
                    agent
                        .protocol(EVENT, send("mouseMoved", x, y, 1, 0))
                        .await?;
                }
                agent
                    .protocol(EVENT, send("mouseReleased", to_x, to_y, 0, 1))
                    .await
            }
            .await;
            agent
                .protocol("Input.setInterceptDrags", hold(false))
                .await?;
            dragged?;
            let url = agent.snapshot(false).await?.page_url;
            agent.point(&url, json!({"x":to_x,"y":to_y})).await;
        }
        _ => {
            let times = match action {
                "double_click" => 2,
                "triple_click" => 3,
                _ => 1,
            };
            for count in 1..=times {
                agent
                    .protocol(EVENT, send("mousePressed", x, y, held, count))
                    .await?;
                agent
                    .protocol(EVENT, send("mouseReleased", x, y, 0, count))
                    .await?;
            }
        }
    }
    after(agent).await
}

/// Turns "Control+Enter" into the two messages WebView2 needs, or `None` if it is not allowed.
fn key_events(combo: &str) -> Option<[Value; 2]> {
    let mut parts: Vec<&str> = combo.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    let mut held = 0;
    for part in parts {
        held |= match part.to_ascii_lowercase().as_str() {
            "alt" => 1,
            "control" | "ctrl" => 2,
            "shift" => 8,
            _ => return None,
        };
    }
    let named = [
        ("Enter", 13, "\r"),
        ("Tab", 9, ""),
        ("Escape", 27, ""),
        ("Backspace", 8, ""),
        ("Delete", 46, ""),
        ("Space", 32, " "),
        ("ArrowUp", 38, ""),
        ("ArrowDown", 40, ""),
        ("ArrowLeft", 37, ""),
        ("ArrowRight", 39, ""),
        ("Home", 36, ""),
        ("End", 35, ""),
        ("PageUp", 33, ""),
        ("PageDown", 34, ""),
    ];
    let (name, code, vk, typed) =
        if let Some((name, vk, typed)) = named.iter().find(|n| n.0.eq_ignore_ascii_case(key)) {
            let shown = if *name == "Space" { " " } else { name };
            (
                shown.to_owned(),
                (*name).to_owned(),
                *vk,
                (*typed).to_owned(),
            )
        } else {
            let letter = key
                .chars()
                .next()
                .filter(|c| key.len() == 1 && c.is_ascii_alphanumeric())?;
            let upper = letter.to_ascii_uppercase();
            // The clipboard belongs to the user.
            if held & 2 != 0 && "CVX".contains(upper) {
                return None;
            }
            let shown = if held & 8 != 0 {
                upper
            } else {
                letter.to_ascii_lowercase()
            };
            let code = if letter.is_ascii_digit() {
                "Digit"
            } else {
                "Key"
            };
            (
                shown.to_string(),
                format!("{code}{upper}"),
                upper as i32,
                shown.to_string(),
            )
        };
    let mut down = json!({"type":"rawKeyDown","key":name,"code":code,"modifiers":held,
        "windowsVirtualKeyCode":vk,"nativeVirtualKeyCode":vk});
    let mut up = down.clone();
    up["type"] = json!("keyUp");
    if held & 3 == 0 && !typed.is_empty() {
        down["type"] = json!("keyDown");
        down["text"] = json!(typed);
    }
    if held == 2 && name == "a" {
        down["commands"] = json!(["selectAll"]);
    }
    Some([down, up])
}

async fn press_key(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    let combo = text(args, "key");
    let Some(events) = key_events(combo) else {
        return Ok(json!({"error":"This key is not available. Use a listed key name."}));
    };
    let times = args["times"].as_u64().unwrap_or(1).clamp(1, 50);
    let target = json!({"name":combo,"element_id":args["element_id"],"times":times});
    let ready = approve(agent, "press_key", "press_key", &target).await?;
    if ready["ready"] != true {
        return Ok(ready);
    }
    for _ in 0..times {
        for event in &events {
            agent
                .protocol("Input.dispatchKeyEvent", event.clone())
                .await?;
        }
    }
    after(agent).await
}

async fn type_keys(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    let typed = args["text"].as_str().unwrap_or_default();
    if typed.is_empty() || typed.len() > 20_000 {
        return Ok(json!({"error":"Give up to 20000 characters of text."}));
    }
    let target = json!({"name":typed,"typing":true});
    let ready = approve(agent, "type_keys", "press_key", &target).await?;
    if ready["ready"] != true {
        return Ok(ready);
    }
    agent
        .protocol("Input.insertText", json!({"text":typed}))
        .await?;
    after(agent).await
}

/// A file an app may send to a website. Keys, app settings and the data of Ventus itself are not.
fn uploadable(path: &str) -> Result<String, &'static str> {
    use std::path::{Component, Path, Prefix};
    let drive = |path: &Path| match path.components().next() {
        Some(Component::Prefix(p)) => matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        _ => false,
    };
    let path = Path::new(path);
    // Checked before opening it: only asking for a network path already signs in to that server.
    if !path.is_absolute() || !drive(path) {
        return Err("Give the full path of a file on a drive of this PC.");
    }
    let full = path
        .canonicalize()
        .map_err(|_| "This file does not exist.")?;
    if !drive(&full) {
        return Err("Files on a network drive cannot be used.");
    }
    if !full
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_UPLOAD)
    {
        return Err("This is not a file, or it is larger than 100 MB.");
    }
    let inside =
        |dir: std::path::PathBuf| dir.canonicalize().is_ok_and(|dir| full.starts_with(dir));
    let private = full.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        name.starts_with('.') || name.eq_ignore_ascii_case("AppData")
    });
    if inside(utils::platform::data_dir()) || (private && !inside(std::env::temp_dir())) {
        return Err("Files in hidden or app data folders are private. Ask the user to upload it.");
    }
    let full = full.to_string_lossy();
    Ok(full.strip_prefix(r"\\?\").unwrap_or(&full).to_owned())
}

async fn upload_file(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    let path = match uploadable(text(args, "path")) {
        Ok(path) => path,
        Err(error) => return Ok(json!({"error":error})),
    };
    let name = path.rsplit('\\').next().unwrap_or_default();
    let target = json!({"name":name,"path":path,"element_id":args["element_id"]});
    let ready = approve(agent, "upload_file", "upload_file", &target).await?;
    if ready["ready"] != true {
        return Ok(ready);
    }
    let context = agent.context.as_ref().map(|(_, id)| *id);
    let field = agent
        .protocol(
            "Runtime.evaluate",
            json!({"contextId":context,"expression":"globalThis.agentFile"}),
        )
        .await?;
    agent
        .protocol(
            "DOM.setFileInputFiles",
            json!({"files":[path],"objectId":field["result"]["objectId"]}),
        )
        .await?;
    after(agent).await
}

/// Reads the console of a page. The page keeps its messages, and switching the console on repeats
/// them as events, so nothing has to listen all the time.
pub(super) fn console(
    view: &WebView,
    pending: PendingAiTools,
    id: String,
) -> windows::core::Result<()> {
    use std::{cell::RefCell, rc::Rc};
    use webview2_com::{
        CallDevToolsProtocolMethodCompletedHandler as Done,
        DevToolsProtocolEventReceivedEventHandler as Handler,
    };
    let core = unsafe { view.controller().CoreWebView2()? };
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut receivers = Vec::new();
    for method in [
        "Runtime.consoleAPICalled",
        "Runtime.exceptionThrown",
        "Log.entryAdded",
    ] {
        let (name, _name) = pcwstr(method);
        let receiver = unsafe { core.GetDevToolsProtocolEventReceiver(name)? };
        let log = seen.clone();
        let handler = Handler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let params = unsafe { read_pwstr(|text| args.ParameterObjectAsJson(text)) };
                log.borrow_mut()
                    .extend(serde_json::from_str(&params).map(console_line));
            }
            Ok(())
        }));
        let mut token = Default::default();
        unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token)? };
        receivers.push((receiver, token));
    }
    let (empty, _empty) = pcwstr("{}");
    let ignore = Done::create(Box::new(|_, _| Ok(())));
    let (runtime, _runtime) = pcwstr("Runtime.enable");
    unsafe { core.CallDevToolsProtocolMethod(runtime, empty, &ignore)? };
    let same = core.clone();
    let finish = Done::create(Box::new(move |_, _| {
        for (receiver, token) in &receivers {
            let _ = unsafe { receiver.remove_DevToolsProtocolEventReceived(*token) };
        }
        let (empty, _empty) = pcwstr("{}");
        for method in ["Runtime.disable", "Log.disable"] {
            let (name, _name) = pcwstr(method);
            let ignore = Done::create(Box::new(|_, _| Ok(())));
            let _ = unsafe { same.CallDevToolsProtocolMethod(name, empty, &ignore) };
        }
        let mut lines = seen.borrow_mut();
        let old = lines.len().saturating_sub(100);
        agent_reply(&pending, &id, lines.drain(old..).collect());
        Ok(())
    }));
    let (log, _log) = pcwstr("Log.enable");
    unsafe { core.CallDevToolsProtocolMethod(log, empty, &finish) }
}

/// One console message, from any of the three kinds of event.
fn console_line(event: Value) -> Value {
    let error = &event["exceptionDetails"];
    let entry = &event["entry"];
    let (level, message, place) = if error.is_object() {
        let what = error["exception"]["description"]
            .as_str()
            .or(error["text"].as_str());
        (json!("error"), what.unwrap_or_default().to_owned(), error)
    } else if entry.is_object() {
        let what = entry["text"].as_str().unwrap_or_default().to_owned();
        (entry["level"].clone(), what, entry)
    } else {
        let said = event["args"].as_array().into_iter().flatten().map(|arg| {
            let value = arg["value"].as_str().or(arg["description"].as_str());
            value.map_or_else(|| arg["value"].to_string(), str::to_owned)
        });
        let said = said.collect::<Vec<_>>().join(" ");
        (
            event["type"].clone(),
            said,
            &event["stackTrace"]["callFrames"][0],
        )
    };
    let message: String = message.chars().take(600).collect();
    // The part after "?" can hold a sign-in code.
    let file = place["url"].as_str().and_then(|url| url.split('?').next());
    let line = place["lineNumber"].as_u64().map(|line| line + 1);
    json!({"level":level,"text":message,"file":file,"line":line})
}

async fn fill_form(agent: &mut BrowserAgent, args: &Value) -> anyhow::Result<Value> {
    let fields = args["fields"].as_array().cloned().unwrap_or_default();
    if fields.is_empty() || fields.len() > MAX_FIELDS {
        return Ok(json!({"error":format!("Give 1 to {MAX_FIELDS} fields.")}));
    }
    let url = agent.ready().await?.page_url;
    let mut steps = Vec::new();
    let mut details = url.clone();
    for field in &fields {
        let id = &field["element_id"];
        let step = match (field["text"].as_str(), field["option"].as_str()) {
            (Some(text), None) => ("type_text", json!({"element_id":id,"text":text})),
            (None, Some(label)) => ("select_option", json!({"element_id":id,"label":label})),
            _ => return Ok(json!({"error":"Give each field either text or option."})),
        };
        let preview = agent.page(&url, step.0, &step.1, false).await?;
        let Some(review) = preview["review"].as_str() else {
            return agent.recover_control(preview).await;
        };
        // The form line repeats every field, once per field.
        details += &format!(
            "\n\n{}",
            review.split("\nForm fields:").next().unwrap_or(review)
        );
        steps.push((
            step,
            preview["label"].clone(),
            preview["destination"].clone(),
        ));
    }
    let names: Vec<&str> = steps.iter().filter_map(|step| step.1.as_str()).collect();
    let prompt = json!({"kind":"fill_form","url":url,"label":steps.len(),"text":names.join(", ")});
    agent.review(details, prompt).await?;
    agent.request(AgentOperation::Activate(url.clone())).await?;
    for (done, ((action, args), label, destination)) in steps.iter().enumerate() {
        // Filling one field changes the form, so look again and accept only the same control.
        let now = agent.page(&url, action, args, false).await?;
        let same = now["label"] == *label && now["destination"] == *destination;
        let target = json!({"element_id":args["element_id"]});
        agent.point(&url, target).await;
        let result = if same {
            agent.page(&url, action, args, true).await?
        } else {
            now
        };
        if result["verified"] != true {
            return Ok(
                json!({"error":"The form changed while filling it. Scan it again and check the fields.",
                "filled":done,"stopped_at":label}),
            );
        }
    }
    Ok(json!({"filled":steps.len(),"instruction":"Nothing was submitted yet."}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_definition_has_a_handler() {
        let mut defined: Vec<_> = definitions().into_iter().map(|t| t.function.name).collect();
        let mut handled = NAMES.map(str::to_owned).to_vec();
        defined.sort();
        handled.sort();
        assert_eq!(defined, handled);
    }

    #[test]
    fn words_must_name_one_control() {
        let found = |labels: &[&str]| -> Vec<Value> {
            labels
                .iter()
                .map(|label| json!({"element_id":label,"text":label}))
                .collect()
        };
        let pick = |words: &str, labels: &[&str]| only_match(words, &found(labels)).cloned();
        assert_eq!(pick("save", &["Save", "Save as"]), Some(json!("Save")));
        assert_eq!(
            pick("cart add", &["Add to cart", "Cart"]),
            Some(json!("Add to cart"))
        );
        assert_eq!(pick("buy", &["Buy", "Buy"]), None);
        assert_eq!(pick("delete", &["Delete file", "Delete all"]), None);
        assert_eq!(pick("delete", &["Keep"]), None);
    }

    #[test]
    fn after_an_action_only_the_changes_are_sent() {
        let page = |url: &str, text: &str| json!({"url":url,"text":text,"links":[],"full":text});
        let long = "A line that stays the same\n".repeat(20);
        let mut seen = None;
        assert!(shorten(page("a", &long), &mut seen)["text"].is_string());
        let next = shorten(page("a", &format!("{long}Saved")), &mut seen);
        assert_eq!(
            (&next["text_added"], &next["text_removed"]),
            (&json!(["Saved"]), &json!([]))
        );
        assert!(next.get("text").is_none() && next.get("full").is_none());
        assert!(shorten(page("b", &long), &mut seen)["text"].is_string());
    }

    #[test]
    fn only_ordinary_files_can_be_uploaded() {
        let dir = std::env::temp_dir().join(format!("ventus-upload-{}", uuid_v4_simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cv.txt");
        std::fs::write(&file, "x").unwrap();
        let path = uploadable(&file.to_string_lossy()).unwrap();
        assert!(
            path.ends_with("cv.txt") && !path.starts_with(r"\\"),
            "{path}"
        );
        for no in [
            "cv.txt",
            r"\\server\share\a.txt",
            r"\\?\UNC\server\a.txt",
            r"\\.\pipe\x",
            "C:",
        ] {
            assert!(uploadable(no).is_err(), "{no}");
        }
        assert!(uploadable(&dir.to_string_lossy()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
        // This repository's own hidden folder stands in for .ssh and the like.
        let hidden = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".git")
            .join("HEAD");
        if hidden.is_file() {
            assert!(uploadable(&hidden.to_string_lossy()).is_err());
        }
    }

    #[test]
    fn console_messages_become_short_lines() {
        let line = console_line(json!({"type":"log","args":[{"value":"total"},{"value":3}],
            "stackTrace":{"callFrames":[{"url":"https://a.test/x.js?code=1","lineNumber":4}]}}));
        assert_eq!(
            line,
            json!({"level":"log","text":"total 3","file":"https://a.test/x.js","line":5})
        );
        let thrown =
            json!({"exceptionDetails":{"text":"Uncaught","exception":{"description":"Error: no"}}});
        assert_eq!(console_line(thrown)["text"], "Error: no");
    }

    #[test]
    fn keys_are_a_fixed_list_and_leave_the_clipboard_alone() {
        let [down, up] = key_events("Control+Enter").unwrap();
        assert_eq!(
            (&down["key"], &down["modifiers"]),
            (&json!("Enter"), &json!(2))
        );
        assert!(down.get("text").is_none());
        assert_eq!(up["type"], "keyUp");
        assert_eq!(key_events("enter").unwrap()[0]["text"], "\r");
        assert_eq!(key_events("Shift+a").unwrap()[0]["text"], "A");
        assert_eq!(key_events("7").unwrap()[0]["code"], "Digit7");
        for no in [
            "",
            "Control+v",
            "ctrl+C",
            "Ctrl+Shift+V",
            "F12",
            "Win+r",
            "ab",
            "+",
        ] {
            assert!(key_events(no).is_none(), "{no}");
        }
    }
}
