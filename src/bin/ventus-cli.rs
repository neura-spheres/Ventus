//! Terminal and MCP front end for a running Ventus. It holds no browser logic: `mcp` passes
//! messages through, and every other command is one MCP tool call.
#![deny(warnings)]

#[cfg(windows)]
#[path = "../utils/ai_apps.rs"]
mod ai_apps;
#[cfg(windows)]
#[allow(dead_code)] // The Ventus side of the handshake.
#[path = "../utils/control_link.rs"]
mod link;

const HELP: &str = "\
Control the Ventus browser that is open on this PC.
Turn it on first: Settings > AI Apps > Let AI apps use Ventus.

  ventus-cli tabs                     list open tabs
  ventus-cli switch <tab id>          show another tab
  ventus-cli url                      address and title of the page
  ventus-cli read [words to find]     read the page
  ventus-cli screenshot [file.jpg]    save a picture of the page
  ventus-cli find <words>             scroll to a control and get its id
  ventus-cli scan                     list buttons, links and fields with their ids
  ventus-cli open <address or words>  open a site or search in this tab
  ventus-cli new [address]            open a new tab
  ventus-cli back | forward | reload
  ventus-cli close <tab id>           close a tab
  ventus-cli wait <text>              wait until the page shows it
  ventus-cli scroll <up|down|top|bottom> [pixels]
  ventus-cli click <id>
  ventus-cli type <id> <text>
  ventus-cli select <id> <option>
  ventus-cli key <key> [id]           press a key, such as Enter or Control+a
  ventus-cli html [css selector]      read the page's code
  ventus-cli console | requests       page errors, and what the page loaded
  ventus-cli upload <file> [id]       put a file into the page
  ventus-cli history <words>          search your history
  ventus-cli call <tool> [json]       use any other tool, see ventus-cli tools
  ventus-cli tools                    list every tool

  ventus-cli apps                     AI apps on this PC, and which are connected
  ventus-cli connect [app]            add Ventus and its skill to one app, or to all
  ventus-cli disconnect [app]         take them out again
  ventus-cli mcp                      serve an AI app (MCP over stdio)

Ventus asks you before it does anything risky. The key comes from VENTUS_KEY.
Exit codes: 0 done, 1 refused or failed, 2 could not reach Ventus or wrong usage.";

/// Turns a typed command into the tool call that does the same thing.
fn tool(args: &[String]) -> Option<(&str, serde_json::Value)> {
    use serde_json::json;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (command, rest) = words.split_first()?;
    Some(match (*command, rest) {
        ("tabs", []) => ("list_tabs", json!({})),
        ("switch", [id]) => ("switch_tab", json!({"tab_id": id})),
        ("url", []) => ("get_current_url", json!({})),
        ("read", []) => ("get_page_text", json!({})),
        ("read", find) => ("get_page_text", json!({"find": find.join(" ")})),
        ("scan", []) => ("get_page_interactive_elements", json!({})),
        ("open", [_, ..]) => ("navigate", json!({"url": rest.join(" ")})),
        ("new", []) => ("new_tab", json!({})),
        ("new", _) => ("new_tab", json!({"url": rest.join(" ")})),
        ("screenshot", [] | [_]) => ("screenshot", json!({})),
        ("find", [_, ..]) => ("find_elements", json!({"query": rest.join(" ")})),
        ("reload", []) => ("reload_page", json!({})),
        ("close", [id]) => ("close_tab", json!({"tab_id": id})),
        ("wait", [_, ..]) => ("wait_for", json!({"text": rest.join(" ")})),
        ("key", [key]) => ("press_key", json!({"key": key})),
        ("key", [key, id]) => ("press_key", json!({"key": key, "element_id": id})),
        ("html", []) => ("get_page_html", json!({})),
        ("html", [_, ..]) => ("get_page_html", json!({"selector": rest.join(" ")})),
        ("console", []) => ("read_console", json!({})),
        ("requests", []) => ("list_requests", json!({})),
        ("upload", [file]) => (
            "upload_file",
            json!({"path": std::path::absolute(file).ok()?}),
        ),
        ("upload", [file, id]) => (
            "upload_file",
            json!({"path": std::path::absolute(file).ok()?, "element_id": id}),
        ),
        ("call", [name]) => (name, json!({})),
        ("call", [name, json]) => (name, serde_json::from_str(json).ok()?),
        ("back", []) => ("go_back", json!({})),
        ("forward", []) => ("go_forward", json!({})),
        ("scroll", [way @ ("up" | "down" | "top" | "bottom")]) => {
            ("scroll_page", json!({"direction": way}))
        }
        ("scroll", [way @ ("up" | "down"), pixels]) => (
            "scroll_page",
            json!({"direction": way, "amount": pixels.parse::<u32>().ok()?}),
        ),
        ("click", [id]) => ("click_element", json!({"element_id": id})),
        ("type", [id, _, ..]) => (
            "type_text",
            json!({"element_id": id, "text": rest[1..].join(" ")}),
        ),
        ("select", [id, _, ..]) => (
            "select_option",
            json!({"element_id": id, "label": rest[1..].join(" ")}),
        ),
        ("history", [_, ..]) => ("search_history", json!({"query": rest.join(" ")})),
        _ => return None,
    })
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result =
        match args.first().map(String::as_str) {
            None | Some("help" | "-h" | "--help") => {
                println!("{HELP}");
                Ok(0)
            }
            Some("--version") => {
                println!("ventus-cli {}", env!("NEURA_APP_VERSION"));
                Ok(0)
            }
            Some("apps" | "connect" | "disconnect") if args.len() <= 2 => apps(&args),
            Some("mcp") if args.len() == 1 => pass_through().await,
            Some("tools") if args.len() == 1 => send("tools/list", serde_json::json!({}))
                .await
                .map(|reply| {
                    for tool in reply["result"]["tools"].as_array().into_iter().flatten() {
                        let [name, about] = ["name", "description"].map(|key| tool[key].as_str());
                        println!(
                            "{}\n  {}\n  {}\n",
                            name.unwrap_or_default(),
                            about.unwrap_or_default(),
                            tool["inputSchema"]["properties"]
                        );
                    }
                    0
                }),
            _ => match tool(&args) {
                Some((name, arguments)) => {
                    let file = (args[0] == "screenshot")
                        .then(|| args.get(1).map_or("ventus-screenshot.jpg", String::as_str));
                    call(name, arguments, file).await
                }
                None => Err("Unknown command. Run ventus-cli help.".into()),
            },
        };
    let code = result.unwrap_or_else(|error| {
        eprintln!("{error}");
        2
    });
    // Not a plain return: a waiting stdin read would keep the process alive.
    std::process::exit(code);
}

/// Settings files of AI apps on this PC. Works while Ventus is closed.
#[cfg(windows)]
fn apps(args: &[String]) -> Result<i32, String> {
    let key = std::env::var(link::KEY_VAR).unwrap_or_default();
    let cli = std::env::current_exe().map_err(|error| error.to_string())?;
    let (cli, app) = (
        cli.to_string_lossy(),
        args.get(1).map_or("", String::as_str),
    );
    if args[0] == "apps" {
        for app in ai_apps::all() {
            println!(
                "{:<16}{:<20}{}",
                app.id,
                app.name,
                app.state(&cli, &key).name()
            );
        }
        return Ok(0);
    }
    if args[0] == "connect" && !link::valid(&key) {
        return Err(no_key());
    }
    println!(
        "{}",
        ai_apps::change_apps(args[0] == "connect", app, &cli, &key)?
    );
    Ok(0)
}

#[cfg(windows)]
fn no_key() -> String {
    format!(
        "{} is missing or incomplete. Copy the setup text again in Ventus: \
         Settings > AI Apps > Use another app or a terminal.",
        link::KEY_VAR
    )
}

#[cfg(windows)]
type Pipe = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(windows)]
type Halves = (
    tokio::io::BufReader<tokio::io::ReadHalf<Pipe>>,
    tokio::io::WriteHalf<Pipe>,
);

#[cfg(windows)]
async fn connect() -> Result<Halves, String> {
    const PIPE_BUSY: i32 = 231;
    let key = std::env::var(link::KEY_VAR).unwrap_or_default();
    if !link::valid(&key) {
        return Err(no_key());
    }
    let name = link::pipe_name(&key);
    let mut tries = 0;
    let pipe = loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(&name) {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && tries < 50 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(_) => {
                return Err(
                    "Could not reach Ventus. Check that it is open, that \"Let AI apps \
                            control Ventus\" is on, and that this app has the current key."
                        .into(),
                )
            }
        }
    };
    let (mut reader, mut writer) = link::halves(pipe);
    let joined = link::join(&mut reader, &mut writer, &key);
    match tokio::time::timeout(std::time::Duration::from_secs(5), joined).await {
        Ok(Ok(())) => Ok((reader, writer)),
        _ => Err("Ventus did not accept the connection.".into()),
    }
}

/// Ends as soon as either side closes, so it never outlives Ventus or the AI app.
#[cfg(windows)]
async fn pass_through() -> Result<i32, String> {
    let (mut reader, mut writer) = connect().await?;
    let (mut stdin, mut stdout) = (tokio::io::stdin(), tokio::io::stdout());
    tokio::select! {
        _ = tokio::io::copy(&mut stdin, &mut writer) => {}
        _ = tokio::io::copy(&mut reader, &mut stdout) => {}
    }
    Ok(0)
}

#[cfg(windows)]
async fn send(method: &str, mut params: serde_json::Value) -> Result<serde_json::Value, String> {
    let (mut reader, mut writer) = connect().await?;
    params["_meta"] = serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": link::MODERN,
        "io.modelcontextprotocol/clientInfo": {
            "name": link::CLI_NAME, "version": env!("NEURA_APP_VERSION")},
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let request =
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let sent = link::write_line(&mut writer, &request.to_string()).await;
    let line = match sent {
        Ok(()) => link::read_line(&mut reader).await.ok().flatten(),
        Err(_) => None,
    };
    line.and_then(|line| serde_json::from_str(&line).ok())
        .ok_or("Lost the connection to Ventus.".into())
}

/// `file` is where a screenshot goes.
#[cfg(windows)]
async fn call(name: &str, arguments: serde_json::Value, file: Option<&str>) -> Result<i32, String> {
    use base64::Engine;
    let params = serde_json::json!({"name": name, "arguments": arguments});
    let reply = send("tools/call", params).await?;
    let result = &reply["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .or(reply["error"]["message"].as_str())
        .unwrap_or("Ventus sent no result.");
    let text = serde_json::from_str::<serde_json::Value>(text)
        .and_then(|value| serde_json::to_string_pretty(&value))
        .unwrap_or_else(|_| text.to_owned());
    if result["isError"] == false {
        if let (Some(file), Some(data)) = (file, result["content"][1]["data"].as_str()) {
            let image = base64::engine::general_purpose::STANDARD.decode(data);
            let image = image.map_err(|error| error.to_string())?;
            std::fs::write(file, image).map_err(|error| format!("{file}: {error}"))?;
            println!("Saved {file}");
        }
        println!("{text}");
        return Ok(0);
    }
    eprintln!("{text}");
    Ok(1)
}

#[cfg(not(windows))]
fn main() {
    let _ = tool(&[]);
    eprintln!("{HELP}\n\nOnly available on Windows.");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::tool;

    fn parse(line: &str) -> Option<(String, String)> {
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        tool(&args).map(|(name, args)| (name.to_owned(), args.to_string()))
    }

    #[test]
    fn commands_become_tool_calls() {
        for (line, name, args) in [
            ("tabs", "list_tabs", "{}"),
            ("screenshot a.jpg", "screenshot", "{}"),
            ("key Enter", "press_key", r#"{"key":"Enter"}"#),
            (
                "html main > h1",
                "get_page_html",
                r#"{"selector":"main > h1"}"#,
            ),
            (r#"call mouse {"x":1}"#, "mouse", r#"{"x":1}"#),
            ("open rust book", "navigate", r#"{"url":"rust book"}"#),
            (
                "read cookie law",
                "get_page_text",
                r#"{"find":"cookie law"}"#,
            ),
            (
                "scroll down 900",
                "scroll_page",
                r#"{"amount":900,"direction":"down"}"#,
            ),
            (
                "type e4 hello there",
                "type_text",
                r#"{"element_id":"e4","text":"hello there"}"#,
            ),
        ] {
            assert_eq!(
                parse(line),
                Some((name.to_owned(), args.to_owned())),
                "{line}"
            );
        }
        for wrong in [
            "",
            "tabs now",
            "open",
            "click",
            "type e4",
            "scroll left",
            "scroll up x",
            "eval 1",
            "call mouse {x",
        ] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
    }
}
