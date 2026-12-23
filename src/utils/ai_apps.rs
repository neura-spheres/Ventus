//! Connects AI apps on this PC: adds the Ventus MCP server to their settings and gives them the
//! Ventus skill. Compiled into both Ventus and `ventus-cli`.
//!
//! These files belong to other programs. Only the `ventus` entry is ever touched, everything else
//! stays byte for byte, comments included.
use serde_json::{json, Value};
use std::{
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
};

pub const SKILL: &str = include_str!("../../skills/ventus/SKILL.md");
const MARK: &str = "Installed by Ventus";
const NAME: &str = "ventus";

pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    /// Exists when the app has been used on this PC.
    folder: PathBuf,
    files: Vec<PathBuf>,
    /// Where the servers are listed. `None` is Codex's TOML file.
    section: Option<&'static str>,
    skills: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Missing,
    Ready,
    Connected,
    /// Has an older key or skill, or points at a Ventus that moved.
    Outdated,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Missing => "missing",
            State::Ready => "ready",
            State::Connected => "connected",
            State::Outdated => "outdated",
        }
    }
}

pub fn all() -> Vec<App> {
    let folder = |name: &str| PathBuf::from(std::env::var_os(name).unwrap_or("?".into()));
    // Like the profile itself, so a test run never touches the user's real AI apps.
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("VENTUS_DATA_DIR") {
        let pc = Path::new(&dir).join("ai-apps");
        return on(&pc, &pc.join("Roaming"), &pc.join("Local"));
    }
    on(
        &folder("USERPROFILE"),
        &folder("APPDATA"),
        &folder("LOCALAPPDATA"),
    )
}

fn on(home: &Path, roaming: &Path, local: &Path) -> Vec<App> {
    // Claude moved its settings out of its Windows package folder. It reads only the newest place,
    // but an entry that Ventus left in an older one has to be updated and removed with it.
    let inside = |parent: &str, rest: &str| -> Vec<PathBuf> {
        let folders = std::fs::read_dir(local.join(parent)).into_iter();
        folders
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                name.starts_with("claude_")
            })
            .map(|entry| entry.path().join(rest))
            .filter(|path| path.is_dir())
            .collect()
    };
    let mut places = inside("Claude-Data", "");
    places.extend(inside("Packages", "LocalCache/Roaming/Claude"));
    places.push(roaming.join("Claude"));
    let claude = places.remove(0);
    let mut claude_files = vec![claude.join("claude_desktop_config.json")];
    claude_files.extend(
        places
            .iter()
            .map(|place| place.join("claude_desktop_config.json"))
            .filter(|file| {
                read(file).is_ok_and(|text| {
                    json_find(&text, "mcpServers").is_some_and(|(_, ours)| ours.is_some())
                })
            }),
    );
    let app = |id, name, folder: PathBuf, file: PathBuf, section| App {
        id,
        name,
        folder,
        files: vec![file],
        section: Some(section),
        skills: Some(home.join(".agents/skills")),
    };
    let servers = "mcpServers";
    let at = |path: &str| home.join(path);
    // Every kind of Antigravity reads the second folder now, older ones the first.
    let (antigravity, gemini) = (at(".gemini/antigravity"), at(".gemini/config"));
    // Windsurf became Devin Desktop, which reads its own folder.
    let (devin, windsurf) = (roaming.join("devin"), at(".codeium/windsurf"));
    vec![
        App {
            skills: Some(at(".claude/skills")),
            ..app(
                "claude-code",
                "Claude Code",
                at(".claude"),
                at(".claude.json"),
                servers,
            )
        },
        App {
            files: claude_files,
            skills: None,
            ..app(
                "claude-desktop",
                "Claude Desktop",
                claude,
                PathBuf::new(),
                servers,
            )
        },
        App {
            section: None,
            ..app("codex", "Codex", at(".codex"), at(".codex/config.toml"), "")
        },
        app(
            "cursor",
            "Cursor",
            at(".cursor"),
            at(".cursor/mcp.json"),
            servers,
        ),
        app(
            "vscode",
            "VS Code",
            roaming.join("Code/User"),
            roaming.join("Code/User/mcp.json"),
            "servers",
        ),
        App {
            files: vec![
                antigravity.join("mcp_config.json"),
                gemini.join("mcp_config.json"),
            ],
            ..app(
                "antigravity",
                "Antigravity",
                if gemini.is_dir() { gemini } else { antigravity },
                PathBuf::new(),
                servers,
            )
        },
        App {
            files: vec![
                devin.join("mcp_config.json"),
                windsurf.join("mcp_config.json"),
            ],
            ..app(
                "windsurf",
                "Windsurf (Devin Desktop)",
                if devin.is_dir() { devin } else { windsurf },
                PathBuf::new(),
                servers,
            )
        },
        app(
            "zed",
            "Zed",
            roaming.join("Zed"),
            roaming.join("Zed/settings.json"),
            "context_servers",
        ),
        app(
            "copilot",
            "GitHub Copilot CLI",
            at(".copilot"),
            at(".copilot/mcp-config.json"),
            servers,
        ),
    ]
}

/// Connects or disconnects one app, or every app found on this PC when `id` is empty.
/// Returns what to tell the user.
pub fn change_apps(
    connect: bool,
    id: &str,
    cli: &str,
    key: &str,
) -> std::result::Result<String, String> {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for app in all() {
        let state = app.state(cli, key);
        let wanted = if id.is_empty() {
            state != State::Missing && (connect || state != State::Ready)
        } else {
            app.id == id
        };
        if !wanted {
            continue;
        }
        let result = if connect {
            app.connect(cli, key)
        } else {
            app.disconnect()
        };
        match result {
            Ok(()) => done.push(app.name),
            Err(error) => failed.push(format!("{}: {error}", app.name)),
        }
    }
    let verb = if connect { "Connected" } else { "Disconnected" };
    match (done.is_empty(), failed.is_empty()) {
        (_, false) => Err(format!(
            "{}Could not change {}.",
            if done.is_empty() {
                String::new()
            } else {
                format!("{verb} {}. ", done.join(", "))
            },
            failed.join(". ")
        )),
        (true, true) if id.is_empty() => Err("No AI apps to change were found on this PC.".into()),
        (true, true) => Err("Unknown app. Run ventus-cli apps for the list.".into()),
        (false, true) => Ok(format!(
            "{verb} {}. Restart {} to finish.",
            done.join(", "),
            if done.len() == 1 { "it" } else { "them" }
        )),
    }
}

/// What an app needs to start the Ventus server.
pub fn entry(id: &str, cli: &str, key: &str) -> Value {
    let mut entry = json!({"command": cli, "args": ["mcp"], "env": {super::link::KEY_VAR: key}});
    match id {
        "claude-code" | "vscode" => entry["type"] = json!("stdio"),
        "copilot" => {
            entry["type"] = json!("local");
            entry["tools"] = json!(["*"]);
        }
        _ => {}
    }
    entry
}

impl App {
    fn files(&self) -> impl Iterator<Item = &PathBuf> {
        let there = |file: &&PathBuf| file.parent().is_some_and(Path::is_dir);
        self.files.iter().filter(there)
    }

    fn current(&self, text: &str) -> Option<String> {
        match self.section {
            None => Some(toml_split(text).1).filter(|ours| !ours.is_empty()),
            Some(section) => {
                let (_, server) = json_find(text, section)?;
                server.map(|(_, value, end)| text[value..end].to_owned())
            }
        }
    }

    pub fn state(&self, cli: &str, key: &str) -> State {
        if !self.folder.is_dir() {
            return State::Missing;
        }
        let ours: Vec<_> = self
            .files()
            .map(|file| read(file).ok().and_then(|text| self.current(&text)))
            .collect();
        if ours.iter().all(Option::is_none) {
            return State::Ready;
        }
        let cli = json!(cli).to_string();
        let good = |text: &Option<String>| {
            text.as_ref()
                .is_some_and(|text| text.contains(&cli) && !key.is_empty() && text.contains(key))
        };
        let skill = self
            .skills
            .as_ref()
            .map(|to| to.join(NAME).join("SKILL.md"));
        let old_skill = skill
            .and_then(|file| read(&file).ok())
            .is_some_and(|text| text.contains(MARK) && text != SKILL);
        if ours.iter().all(good) && !old_skill {
            State::Connected
        } else {
            State::Outdated
        }
    }

    pub fn connect(&self, cli: &str, key: &str) -> Result<()> {
        if !self.folder.is_dir() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "it was not found on this PC",
            ));
        }
        self.change(Some(&entry(self.id, cli, key)))?;
        let Some(skills) = &self.skills else {
            return Ok(());
        };
        let file = skills.join(NAME).join("SKILL.md");
        // A skill with this name that someone else wrote stays theirs.
        if !file.exists() || read(&file)?.contains(MARK) {
            write(&file, SKILL)?;
        }
        Ok(())
    }

    pub fn disconnect(&self) -> Result<()> {
        if !self.folder.is_dir() {
            return Ok(());
        }
        self.change(None)?;
        let shared = |app: &App| {
            app.id != self.id
                && app.skills == self.skills
                && !matches!(app.state("", ""), State::Missing | State::Ready)
        };
        if let Some(skills) = self.skills.as_ref().filter(|_| !all().iter().any(shared)) {
            let folder = skills.join(NAME);
            let file = folder.join("SKILL.md");
            if file.exists() && read(&file)?.contains(MARK) {
                std::fs::remove_file(file)?;
                // Fails, and should, when the user put something else in there.
                let _ = std::fs::remove_dir(folder);
            }
        }
        Ok(())
    }

    fn change(&self, entry: Option<&Value>) -> Result<()> {
        for file in self.files() {
            let before = read(file)?;
            let odd = || {
                let name = file.display();
                Error::new(
                    ErrorKind::InvalidData,
                    format!("{name} has a format Ventus does not know, so it was left alone"),
                )
            };
            let after = match self.section {
                None => toml_set(&before, entry).ok_or_else(odd)?,
                Some(section) => json_set(&before, section, entry).ok_or_else(odd)?,
            };
            if after != before {
                write(file, &after)?;
            }
        }
        Ok(())
    }
}

fn read(file: &Path) -> Result<String> {
    match std::fs::read_to_string(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

/// Replaces the file in one step, so an app never sees half of it.
fn write(file: &Path, text: &str) -> Result<()> {
    // Follows a link, such as one into a folder of synced settings.
    let file = file.canonicalize().unwrap_or_else(|_| file.to_owned());
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut draft = file.clone().into_os_string();
    draft.push(".ventus-tmp");
    std::fs::write(&draft, text)?;
    std::fs::rename(&draft, &file).inspect_err(|_| {
        let _ = std::fs::remove_file(&draft);
    })
}

/// Skips spaces and comments.
fn skip(text: &str, mut at: usize) -> usize {
    loop {
        let rest = &text[at..];
        let blank = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        at += rest.len() - blank.len();
        at += if blank.starts_with("//") {
            blank.find('\n').unwrap_or(blank.len())
        } else if blank.starts_with("/*") {
            blank.find("*/").map_or(blank.len(), |end| end + 2)
        } else {
            return at;
        };
    }
}

/// Where the JSON value that starts here ends.
fn value_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let string = |mut at: usize| loop {
        at += 1;
        match bytes.get(at)? {
            b'\\' => at += 1,
            b'"' => return Some(at + 1),
            _ => {}
        }
    };
    match bytes.get(start)? {
        b'"' => string(start),
        b'{' | b'[' => {
            let (mut at, mut depth) = (start, 0);
            loop {
                match bytes.get(at)? {
                    b'"' => {
                        at = string(at)?;
                        continue;
                    }
                    b'/' => {
                        let next = skip(text, at);
                        if next > at {
                            at = next;
                            continue;
                        }
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => depth -= 1,
                    _ => {}
                }
                at += 1;
                if depth == 0 {
                    return Some(at);
                }
            }
        }
        _ => {
            let word = text[start..].find(|c: char| !(c.is_alphanumeric() || "+-.".contains(c)))?;
            (word > 0).then_some(start + word)
        }
    }
}

/// Start of the key, start and end of the value.
type Member = (usize, usize, usize);

/// The members of the object that opens here. `None` when it is not a complete object.
fn members(text: &str, open: usize) -> Option<Vec<(String, Member)>> {
    if text.as_bytes().get(open)? != &b'{' {
        return None;
    }
    let mut found = Vec::new();
    let mut at = skip(text, open + 1);
    loop {
        match text.as_bytes().get(at)? {
            b'}' => return Some(found),
            b'"' => {}
            _ => return None,
        }
        let end = value_end(text, at)?;
        let name = serde_json::from_str(&text[at..end]).ok()?;
        let colon = skip(text, end);
        if text.as_bytes().get(colon)? != &b':' {
            return None;
        }
        let value = skip(text, colon + 1);
        let done = value_end(text, value)?;
        found.push((name, (at, value, done)));
        at = skip(text, done);
        match text.as_bytes().get(at)? {
            b',' => at = skip(text, at + 1),
            b'}' => {}
            _ => return None,
        }
    }
}

/// The list of servers, and the Ventus entry in it.
fn json_find(text: &str, section: &str) -> Option<(usize, Option<Member>)> {
    let named = |open: usize, name: &str| {
        let all = members(text, open)?;
        // Apps use the last one when a name is there twice.
        Some(all.into_iter().rev().find(|(key, _)| key == name))
    };
    let (_, (_, list, _)) = named(skip(text, 0), section)??;
    Some((list, named(list, NAME)?.map(|(_, member)| member)))
}

fn json_set(before: &str, section: &str, entry: Option<&Value>) -> Option<String> {
    let blank = skip(before, 0) == before.len();
    let made = format!(
        "{before}{}{{}}",
        if before.contains('/') { "\n" } else { "" }
    );
    let text = if blank { &made } else { before };
    let root = skip(text, 0);
    let top = members(text, root)?;
    if blank && entry.is_none() {
        return Some(before.to_owned());
    }
    // Goes first, so the comma after it is always right.
    let insert = |open: usize, empty: bool, line: String, close: &str| {
        let end = if empty { close } else { "," };
        format!("{}{line}{end}{}", &text[..=open], &text[open + 1..])
    };
    let pretty = |entry: &Value, indent: &str| {
        let text = serde_json::to_string_pretty(entry).ok()?;
        Some(text.replace('\n', &format!("\n{indent}")))
    };
    if !top.iter().any(|(key, _)| key == section) {
        let Some(entry) = entry else {
            return Some(text.to_owned());
        };
        let list = json!({ section: { NAME: entry } });
        let list = pretty(&list, "")?;
        // Without the outer braces: this goes into the object that is already there.
        let line = list[1..list.len() - 1].trim_end().to_owned();
        return checked(text, insert(root, top.is_empty(), line, "\n"), section);
    }
    let (list, ours) = json_find(text, section)?;
    let after = match (ours, entry) {
        (None, None) => return Some(text.to_owned()),
        (Some((_, value, end)), Some(entry)) => {
            format!(
                "{}{}{}",
                &text[..value],
                pretty(entry, "    ")?,
                &text[end..]
            )
        }
        (None, Some(entry)) => {
            let line = format!("\n    \"{NAME}\": {}", pretty(entry, "    ")?);
            insert(list, members(text, list)?.is_empty(), line, "\n  ")
        }
        (Some((start, _, end)), None) => {
            // Takes the comma along, and keeps every comment around the entry.
            let ends_line = |rest: &str| {
                rest.trim_start_matches([' ', '\t'])
                    .starts_with(['\r', '\n'])
            };
            let next = skip(text, end);
            if text.as_bytes().get(next) == Some(&b',') {
                let (head, note, tail) = (&text[..start], &text[end..next], &text[next + 1..]);
                if ends_line(tail) {
                    format!("{}{note}{tail}", head.trim_end())
                } else {
                    format!("{head}{note}{}", tail.trim_start_matches([' ', '\t']))
                }
            } else {
                let others = members(text, list)?.into_iter().map(|(_, (.., end))| end);
                let comma = others.filter(|end| *end < start).max();
                let (head, gap) = match comma.map(|end| skip(text, end)) {
                    Some(comma) => (&text[..comma], &text[comma + 1..start]),
                    None => (&text[..=list], &text[list + 1..start]),
                };
                let tail = &text[end..];
                let bare = gap.trim().is_empty() || ends_line(tail);
                format!("{head}{}{tail}", if bare { gap.trim_end() } else { gap })
            }
        }
    };
    checked(text, after, section)
}

/// Last safety net for files that are plain JSON: apart from our entry, nothing may differ.
fn checked(before: &str, after: String, section: &str) -> Option<String> {
    let rest = |text: &str| {
        let mut value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        if let Some(list) = value.get_mut(section).and_then(Value::as_object_mut) {
            list.remove(NAME);
            if list.is_empty() {
                value.as_object_mut()?.remove(section);
            }
        }
        Some(value)
    };
    match rest(before) {
        Some(value) => (rest(&after)? == value).then_some(after),
        None => members(&after, skip(&after, 0)).map(|_| after),
    }
}

/// A TOML key without quotes and spaces.
fn plain(key: &str) -> String {
    key.replace(['"', '\'', ' ', '\t'], "")
}

/// Splits Codex's settings into everything else and the Ventus tables.
fn toml_split(text: &str) -> (String, String) {
    let (mut rest, mut ours, mut inside) = (String::new(), String::new(), false);
    // Comments and blank lines after our table belong to what follows them.
    let mut held = String::new();
    for line in text.split_inclusive('\n') {
        let start = line.trim_start();
        if inside && (start.is_empty() || start.starts_with('#')) {
            held.push_str(line);
            continue;
        }
        if start.starts_with('[') {
            inside = plain(start.trim_start_matches('['))
                .strip_prefix("mcp_servers.ventus")
                .is_some_and(|end| end.starts_with([']', '.']));
        }
        let part = if inside { &mut ours } else { &mut rest };
        part.push_str(&std::mem::take(&mut held));
        part.push_str(line);
    }
    rest.push_str(&held);
    (rest, ours)
}

/// Whether the servers, or ours, are written in a way that a table further down would repeat,
/// which makes the whole file invalid.
fn toml_inline(text: &str) -> bool {
    let mut table = String::new();
    text.lines().map(str::trim_start).any(|line| {
        if line.starts_with('[') {
            let name = line.trim_start_matches('[').split(']').next();
            table = plain(name.unwrap_or_default()) + ".";
            return false;
        }
        let Some((key, _)) = line.split_once('=') else {
            return false;
        };
        let path = table.clone() + &plain(key);
        path == "mcp_servers"
            || path == "mcp_servers.ventus"
            || path.starts_with("mcp_servers.ventus.")
    })
}

fn toml_set(before: &str, entry: Option<&Value>) -> Option<String> {
    let (mut text, _) = toml_split(before);
    if entry.is_some() && toml_inline(&text) {
        return None;
    }
    if let Some(entry) = entry {
        let text_end = text.trim_end().len();
        text.truncate(text_end);
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        // JSON strings are valid TOML strings.
        let var = super::link::KEY_VAR;
        text.push_str(&format!(
            "[mcp_servers.{NAME}]\ncommand = {}\nargs = {}\nenv = {{ {var} = {} }}\n",
            entry["command"], entry["args"], entry["env"][var]
        ));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLI: &str = r"C:\Program Files\Ventus\ventus-cli.exe";

    #[test]
    fn json_keeps_everything_else() {
        let entry = entry("cursor", CLI, "KEY");
        let set = |text: &str| json_set(text, "mcpServers", Some(&entry)).unwrap();
        let value = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        for text in [
            "",
            "{}",
            "{ }\n",
            r#"{"a":1}"#,
            r#"{"mcpServers":{}}"#,
            r#"{"z": 1.10, "mcpServers": {"x": {"command": "}\"{"}}, "a": [1, {"b": null}]}"#,
            "\u{feff}{\r\n  \"mcpServers\": {\r\n    \"x\": {}\r\n  }\r\n}\r\n",
        ] {
            let added = set(text);
            let clean = added.trim_start_matches('\u{feff}');
            assert_eq!(
                value(clean)["mcpServers"]["ventus"]["command"],
                CLI,
                "{text}"
            );
            assert_eq!(set(&added), added, "connecting twice changes nothing");
            let removed = json_set(&added, "mcpServers", None).unwrap();
            assert!(!removed.contains("ventus"), "{removed}");
            if text.contains("\"x\"") {
                assert_eq!(removed.contains("1.10"), text.contains("1.10"));
                assert!(removed.contains("\"x\""));
            }
            value(removed.trim_start_matches('\u{feff}'));
        }
        // Ventus as the last or middle entry.
        let last = r#"{"mcpServers": {"x": {}, "ventus": {"command": "old"}}}"#;
        assert_eq!(
            json_set(last, "mcpServers", None).unwrap(),
            r#"{"mcpServers": {"x": {}}}"#
        );
    }

    #[test]
    fn comments_survive_and_broken_files_are_left_alone() {
        let entry = entry("zed", CLI, "KEY");
        let zed = "// Zed settings\n{\n  /* { */ \"theme\": \"One\", // }\n  \"context_servers\": {\n    \"x\": {\"command\": \"y\"},\n  },\n}\n";
        let added = json_set(zed, "context_servers", Some(&entry)).unwrap();
        assert!(added.contains("// }") && added.contains("/* { */") && added.contains("KEY"));
        assert_eq!(json_set(&added, "context_servers", None).unwrap(), zed);
        // Comments right next to the entry are the user's, wherever it stands.
        for text in [
            "{\n  \"context_servers\": {\n    // about x\n    \"x\": {}\n  }\n}\n",
            "{\n  \"context_servers\": { // mine\n    \"x\": {}, // x\n  }\n}\n",
            "// only a comment\n",
            "/* a */ // b",
        ] {
            let added = json_set(text, "context_servers", Some(&entry)).unwrap();
            let removed = json_set(&added, "context_servers", None).unwrap();
            assert!(added.contains("KEY") && !removed.contains("KEY"));
            for note in [
                "// about x",
                "// mine",
                "// x",
                "// only a comment",
                "/* a */ // b",
            ] {
                assert_eq!(removed.contains(note), text.contains(note), "{removed}");
            }
            assert!(members(&removed, skip(&removed, 0)).is_some(), "{removed}");
        }
        for (text, left) in [
            (
                "{\"context_servers\": {\n\"a\": 1, // a\n\"ventus\": {} // v\n}}",
                "{\"context_servers\": {\n\"a\": 1 // a\n // v\n}}",
            ),
            (
                "{\"context_servers\": {\n\"a\": 1, // a\n\"ventus\": {}, \"b\": 2}}",
                "{\"context_servers\": {\n\"a\": 1, // a\n\"b\": 2}}",
            ),
        ] {
            assert_eq!(json_set(text, "context_servers", None).unwrap(), left);
        }
        for broken in ["{", "[]", "{\"a\":}", "{\"mcpServers\": []}", "nonsense"] {
            assert!(
                json_set(broken, "mcpServers", Some(&entry)).is_none(),
                "{broken}"
            );
        }
    }

    #[test]
    fn codex_tables_are_replaced_not_repeated() {
        let entry = entry("codex", CLI, "KEY");
        let before = "model = \"x\"\n\n[mcp_servers.ventus]\ncommand = \"old\"\n\n[mcp_servers.ventus.env]\nVENTUS_KEY = \"old\"\n\n[mcp_servers.ventus2]\ncommand = \"other\"\n";
        let after = toml_set(before, Some(&entry)).unwrap();
        assert_eq!(after.matches("[mcp_servers.ventus]").count(), 1);
        assert!(!after.contains("old") && after.contains("[mcp_servers.ventus2]"));
        assert!(after.contains(r#"env = { VENTUS_KEY = "KEY" }"#));
        assert_eq!(toml_set(&after, Some(&entry)).unwrap(), after);
        assert!(!toml_set(&after, None).unwrap().contains("ventus]"));
        for odd in [
            "mcp_servers = {}\n",
            "mcp_servers.ventus = {}\n",
            "[mcp_servers]\n'ventus' = { command = \"x\" }\n",
            "[mcp_servers]\nventus.command = \"x\"\n",
        ] {
            assert!(toml_set(odd, Some(&entry)).is_none(), "{odd}");
        }
        let notes =
            "[mcp_servers.ventus]\ncommand = \"old\"\n\n# about x\n[mcp_servers.x]\na = 1\n# end\n";
        for entry in [None, Some(&entry)] {
            let after = toml_set(notes, entry).unwrap();
            assert!(
                after.contains("# about x\n[mcp_servers.x]\na = 1\n# end"),
                "{after}"
            );
        }
    }

    #[test]
    fn claude_is_connected_where_it_reads_its_settings() {
        let pc = std::env::temp_dir().join(format!("ventus-claude-{}", std::process::id()));
        let old = pc.join("Packages/Claude_x/LocalCache/Roaming/Claude");
        let new = pc.join("Claude-Data/claude_x");
        let claude = || {
            let apps = on(&pc, &pc.join("Roaming"), &pc).into_iter();
            apps.into_iter()
                .find(|app| app.id == "claude-desktop")
                .unwrap()
        };
        let text = |folder: &Path| read(&folder.join("claude_desktop_config.json")).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        claude().connect(CLI, "KEY").unwrap();
        assert!(text(&old).contains("KEY"));
        assert_eq!(claude().state(CLI, "KEY"), State::Connected);

        std::fs::create_dir_all(&new).unwrap();
        assert_eq!(claude().state(CLI, "KEY"), State::Outdated);
        claude().connect(CLI, "KEY").unwrap();
        assert!(text(&new).contains("KEY"));
        assert_eq!(claude().state(CLI, "KEY"), State::Connected);
        claude().disconnect().unwrap();
        assert!(!text(&new).contains("KEY") && !text(&old).contains("KEY"));
        // An old folder without our entry stays untouched.
        claude().connect(CLI, "KEY").unwrap();
        assert!(!text(&old).contains("KEY"));
        std::fs::remove_dir_all(pc).unwrap();
    }

    #[test]
    fn renamed_apps_are_connected_in_their_old_and_new_folders() {
        let pc = std::env::temp_dir().join(format!("ventus-renamed-{}", std::process::id()));
        let app = |id| {
            let apps = on(&pc, &pc.join("Roaming"), &pc).into_iter();
            apps.into_iter().find(|app| app.id == id).unwrap()
        };
        for (id, old, new) in [
            ("antigravity", ".gemini/antigravity", ".gemini/config"),
            ("windsurf", ".codeium/windsurf", "Roaming/devin"),
        ] {
            assert_eq!(app(id).state(CLI, "KEY"), State::Missing);
            for folder in [new, old] {
                std::fs::create_dir_all(pc.join(folder)).unwrap();
                assert_ne!(app(id).state(CLI, "KEY"), State::Connected);
                app(id).connect(CLI, "KEY").unwrap();
                assert_eq!(app(id).state(CLI, "KEY"), State::Connected);
                let text = read(&pc.join(folder).join("mcp_config.json")).unwrap();
                assert!(text.contains("KEY"));
            }
        }
        std::fs::remove_dir_all(pc).unwrap();
    }

    #[test]
    fn an_app_connects_and_disconnects() {
        let pc = std::env::temp_dir().join(format!("ventus-ai-apps-{}", std::process::id()));
        for folder in [".claude", ".cursor", ".codex"] {
            std::fs::create_dir_all(pc.join(folder)).unwrap();
        }
        let apps = on(&pc, &pc.join("Roaming"), &pc.join("Local"));
        let app = |id: &str| apps.iter().find(|app| app.id == id).unwrap();
        assert_eq!(app("zed").state(CLI, "KEY"), State::Missing);
        assert!(app("zed").connect(CLI, "KEY").is_err());
        for id in ["claude-code", "cursor", "codex"] {
            assert_eq!(app(id).state(CLI, "KEY"), State::Ready);
            app(id).connect(CLI, "KEY").unwrap();
            assert_eq!(app(id).state(CLI, "KEY"), State::Connected);
            assert_eq!(app(id).state(CLI, "NEW"), State::Outdated);
        }
        assert!(pc.join(".claude/skills/ventus/SKILL.md").exists());
        assert!(pc.join(".agents/skills/ventus/SKILL.md").exists());
        app("claude-code").disconnect().unwrap();
        assert_eq!(app("claude-code").state(CLI, "KEY"), State::Ready);
        assert!(!pc.join(".claude/skills/ventus").exists());
        std::fs::remove_dir_all(pc).unwrap();
    }
}
