//! Finds and reads the bookmarks of other browsers, and reads and writes the HTML file that they all
//! import and export.
//! Their files are only ever read. Saving is up to `repositories::import_bookmarks`.
use crate::storage::cloud_merge::{bar_order, folder_order};
use crate::storage::repositories::{Bookmark, BookmarkFolder};
use crate::ui::events::BarOrderRef;
use crate::utils::url::clean_tracking_url;
use anyhow::{ensure, Context, Result};
use regex::{Captures, Regex};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const OTHER: &str = "Other bookmarks";
const LONGEST_NAME: usize = 200;
/// Folders further inside are left out, and what they hold goes into the last one.
const DEEPEST: usize = 32;
const LONGEST_URL: usize = 8000;
const LARGEST_FILE: u64 = 100 * 1024 * 1024;
/// Chrome keeps the bookmarks of a signed-in account in the second one.
const CHROMIUM_FILES: [&str; 2] = ["Bookmarks", "AccountBookmarks"];
const FIREFOX_FILE: &str = "places.sqlite";
const COPY_PREFIX: &str = "ventus-import-";

/// Folders below the local app data that hold one folder for each profile.
const LOCAL: [(&str, &str); 14] = [
    ("Google Chrome", r"Google\Chrome\User Data"),
    ("Google Chrome Beta", r"Google\Chrome Beta\User Data"),
    ("Google Chrome Dev", r"Google\Chrome Dev\User Data"),
    ("Google Chrome Canary", r"Google\Chrome SxS\User Data"),
    ("Microsoft Edge", r"Microsoft\Edge\User Data"),
    ("Brave", r"BraveSoftware\Brave-Browser\User Data"),
    ("Vivaldi", r"Vivaldi\User Data"),
    ("Comet", r"Perplexity\Comet\User Data"),
    ("Ecosia", r"EcosiaBrowser\User Data"),
    ("Yandex Browser", r"Yandex\YandexBrowser\User Data"),
    ("Cốc Cốc", r"CocCoc\Browser\User Data"),
    ("Thorium", r"Thorium\User Data"),
    ("Chromium", r"Chromium\User Data"),
    // Firefox from the Microsoft Store.
    (
        "Firefox",
        r"Packages\Mozilla.Firefox_n80bbvh6b1yt2\LocalCache\Roaming\Mozilla\Firefox\Profiles",
    ),
];
/// The same below the roaming app data.
const ROAMING: [(&str, &str); 7] = [
    ("Firefox", r"Mozilla\Firefox\Profiles"),
    ("Zen", r"zen\Profiles"),
    ("LibreWolf", r"librewolf\Profiles"),
    ("Waterfox", r"Waterfox\Profiles"),
    ("Floorp", r"Floorp\Profiles"),
    ("Opera", r"Opera Software\Opera Stable"),
    ("Opera GX", r"Opera Software\Opera GX Stable"),
];

/// A browser profile on this computer that has bookmarks.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Source {
    /// The folder of the profile. `read` takes it.
    pub path: PathBuf,
    pub browser: &'static str,
    /// Empty when the browser has only one.
    pub profile: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The folders around it, from the outside in. Empty: on the bookmarks bar itself.
    pub folder: Vec<String>,
    /// Empty when the other browser shows only the icon.
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub items: Vec<Item>,
    /// Entries that are no web page, such as `javascript:` or `file:`.
    pub skipped: usize,
}

impl Found {
    fn push(&mut self, place: &Place, title: &str, url: &str) {
        match page_url(url).filter(|url| url.len() <= LONGEST_URL) {
            Some(url) => self.items.push(Item {
                folder: place.loose.clone(),
                title: tidy(title),
                url,
            }),
            None => self.skipped += 1,
        }
    }
}

/// Where the entries of one folder go.
#[derive(Debug, Clone, Default)]
struct Place {
    /// The folders around bookmarks that lie right here.
    loose: Vec<String>,
    /// The folders around the folders in here.
    prefix: Vec<String>,
}

impl Place {
    /// Outside the bookmarks bar: loose bookmarks get a folder, and folders go on the bar.
    fn shelf(name: &str) -> Self {
        Self {
            loose: vec![name.into()],
            prefix: Vec::new(),
        }
    }

    fn enter(&self, name: &str) -> Self {
        let mut name = tidy(name);
        if name.is_empty() {
            name = "Unnamed folder".into();
        }
        let mut path = self.prefix.clone();
        if path.len() < DEEPEST {
            path.push(name);
        }
        Self {
            loose: path.clone(),
            prefix: path,
        }
    }
}

/// What Ventus called a folder inside another before it had such folders: "Food / Recipes".
pub fn flat_name(path: &[String]) -> String {
    let join = |all: String, name: &String| tidy(&format!("{all} / {name}"));
    path[1..].iter().fold(path[0].clone(), join)
}

/// The address of a web page as its tab shows it, or the bookmark star would not know the page.
pub fn page_url(url: &str) -> Option<String> {
    let url = clean_tracking_url(url.trim());
    let url = url::Url::parse(&url).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.into())
}

fn tidy(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().take(LONGEST_NAME).collect()
}

/// Every browser profile on this computer that has bookmarks. Reads files, so not on the main thread.
pub fn sources() -> Vec<Source> {
    remove_old_copies();
    let Some(dirs) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    sources_in(dirs.data_local_dir(), dirs.data_dir())
}

fn sources_in(local: &Path, roaming: &Path) -> Vec<Source> {
    let local = LOCAL.iter().map(|(name, path)| (*name, local.join(path)));
    let roaming = ROAMING
        .iter()
        .map(|(name, path)| (*name, roaming.join(path)));
    let mut all = Vec::new();
    for (browser, root) in local.chain(roaming) {
        let mut folders: Vec<PathBuf> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        folders.sort();
        // Older versions of Opera have no folder for the profile.
        folders.insert(0, root.clone());
        let names = profile_names(&root);
        let mut found: Vec<Source> = folders
            .into_iter()
            .filter_map(|path| {
                let count = read_profile(&path).ok()?.items.len();
                let folder = path.file_name()?.to_string_lossy();
                let profile = names.get(folder.as_ref()).cloned().unwrap_or_else(|| {
                    // Firefox calls its folders "a1b2c3d4.default-release".
                    let name = folder.split_once('.').map(|(_, name)| name.to_string());
                    name.unwrap_or_else(|| folder.to_string())
                });
                (count > 0).then_some(Source {
                    path,
                    browser,
                    profile,
                    count,
                })
            })
            .collect();
        if let [only] = found.as_mut_slice() {
            only.profile.clear();
        }
        all.append(&mut found);
    }
    all
}

/// Folder to the name the user gave the profile, in browsers based on Chromium.
fn profile_names(root: &Path) -> HashMap<String, String> {
    let state = std::fs::read_to_string(root.join("Local State")).unwrap_or_default();
    let state: Value = serde_json::from_str(&state).unwrap_or_default();
    let profiles = state["profile"]["info_cache"].as_object();
    let named = profiles.into_iter().flatten().filter_map(|(folder, info)| {
        let name = info["name"].as_str().filter(|name| !name.is_empty())?;
        Some((folder.clone(), name.to_string()))
    });
    named.collect()
}

/// Reads a profile folder, or an exported HTML file. The outermost error is written for the user.
pub fn read(path: &Path) -> Result<Found> {
    read_any(path).map_err(|error| {
        if error.is::<std::io::Error>() || error.is::<rusqlite::Error>() {
            return error.context(
                "The bookmarks can't be read. If the other browser is open, close it and try again.",
            );
        }
        error
    })
}

fn read_any(path: &Path) -> Result<Found> {
    if path.is_dir() {
        return read_profile(path);
    }
    let size = std::fs::metadata(path)?.len();
    ensure!(
        size <= LARGEST_FILE,
        "That file is too big to be a bookmarks file."
    );
    let found = read_html(&String::from_utf8_lossy(&std::fs::read(path)?));
    ensure!(
        !found.items.is_empty(),
        "There are no bookmarks in that file. Choose the HTML file your other browser exported."
    );
    Ok(found)
}

fn read_profile(folder: &Path) -> Result<Found> {
    if folder.join(FIREFOX_FILE).is_file() {
        return read_firefox(folder);
    }
    let mut found = Found::default();
    let (mut any, mut failed) = (false, None);
    for file in CHROMIUM_FILES {
        let path = folder.join(file);
        if path.is_file() {
            let text = std::fs::read_to_string(path).map_err(Into::into);
            match text.and_then(|text| read_chromium(&text, &mut found)) {
                Ok(()) => any = true,
                Err(error) => failed = Some(error),
            }
        }
    }
    // One damaged file doesn't hide the bookmarks in the other.
    if let Some(error) = failed.filter(|_| !any) {
        return Err(error);
    }
    ensure!(any, "That browser has no bookmarks any more.");
    Ok(found)
}

fn read_chromium(text: &str, found: &mut Found) -> Result<()> {
    let file: Value = serde_json::from_str(text).context("The bookmarks file can't be read.")?;
    let roots = &file["roots"];
    walk(&roots["bookmark_bar"], &Place::default(), found);
    walk(&roots["other"], &Place::shelf(OTHER), found);
    walk(&roots["synced"], &Place::shelf("Mobile bookmarks"), found);
    // Opera keeps its Speed Dial and unsorted bookmarks here.
    for (key, node) in roots["custom_root"].as_object().into_iter().flatten() {
        if key != "trash" {
            let name = node["name"].as_str().filter(|name| !name.is_empty());
            walk(node, &Place::shelf(name.unwrap_or(OTHER)), found);
        }
    }
    Ok(())
}

/// Never deep: the JSON reader refuses more than 128 levels.
fn walk(folder: &Value, place: &Place, found: &mut Found) {
    for node in folder["children"].as_array().into_iter().flatten() {
        let name = node["name"].as_str().unwrap_or_default();
        match node["url"].as_str() {
            // What Vivaldi puts into a bookmark without an address, which many use as a separator.
            Some(url) if url.starts_with("http://bookmark.placeholder.") => {}
            Some(url) => found.push(place, name, url),
            None => walk(node, &place.enter(name), found),
        }
    }
}

/// An open Firefox locks its database, so this reads a copy, with the changes still in the log.
fn read_firefox(folder: &Path) -> Result<Found> {
    let copy = std::env::temp_dir().join(format!("{COPY_PREFIX}{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&copy)?;
    let read = || {
        let database = copy.join(FIREFOX_FILE);
        std::fs::copy(folder.join(FIREFOX_FILE), &database)?;
        let log = format!("{FIREFOX_FILE}-wal");
        if folder.join(&log).is_file() {
            std::fs::copy(folder.join(&log), copy.join(&log))?;
        }
        let conn = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        read_places(&conn)
    };
    let found = read();
    let _ = std::fs::remove_dir_all(&copy);
    found
}

/// A copy holds the history of the other browser. Closing Ventus halfway through leaves it behind.
fn remove_old_copies() {
    let hour = std::time::Duration::from_secs(3600);
    let entries = std::fs::read_dir(std::env::temp_dir());
    for entry in entries.into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(COPY_PREFIX);
        // A newer one may be in use by another window.
        let age = entry.metadata().and_then(|m| m.modified());
        if ours && age.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > hour)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

struct Row {
    id: i64,
    guid: String,
    title: String,
    /// None for a folder.
    url: Option<String>,
}

fn read_places(conn: &Connection) -> Result<Found> {
    let mut children: HashMap<i64, Vec<Row>> = HashMap::new();
    // 1 is a bookmark and 2 a folder. The rest are separators.
    let mut stmt = conn.prepare(
        "SELECT b.parent, b.id, b.guid, COALESCE(b.title, ''), CASE b.type WHEN 1 THEN COALESCE(p.url, '') END
         FROM moz_bookmarks b LEFT JOIN moz_places p ON p.id = b.fk
         WHERE b.type IN (1, 2) ORDER BY b.parent, b.position",
    )?;
    let rows = stmt.query_map([], |row| {
        let entry = Row {
            id: row.get(1)?,
            guid: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            title: row.get(3)?,
            url: row.get(4)?,
        };
        Ok((row.get(0)?, entry))
    })?;
    for row in rows {
        let (parent, row) = row?;
        children.entry(parent).or_default().push(row);
    }
    let mut found = Found::default();
    for (guid, place) in [
        ("toolbar_____", Place::default()),
        ("menu________", Place::shelf("Bookmarks menu")),
        ("unfiled_____", Place::shelf(OTHER)),
        ("mobile______", Place::shelf("Mobile bookmarks")),
    ] {
        let root = children.values().flatten().find(|row| row.guid == guid);
        if let Some(root) = root.map(|root| root.id) {
            walk_places(&mut children, root, &place, &mut found);
        }
    }
    Ok(found)
}

/// Takes each folder out as it goes, so a damaged database with a loop still ends.
fn walk_places(
    children: &mut HashMap<i64, Vec<Row>>,
    folder: i64,
    place: &Place,
    found: &mut Found,
) {
    for row in children.remove(&folder).unwrap_or_default() {
        match &row.url {
            // Saved searches, such as "Most visited".
            Some(url) if url.starts_with("place:") => {}
            Some(url) => found.push(place, &row.title, url),
            None => walk_places(children, row.id, &place.enter(&row.title), found),
        }
    }
}

/// The Netscape bookmark format: `<DT><H3>` names a folder, and the `<DL>` after it holds its
/// entries. Tags are often left open and never nest as HTML should, so this only looks at the few
/// that matter, in their order.
fn read_html(text: &str) -> Found {
    static PARTS: LazyLock<Regex> = LazyLock::new(|| {
        let attributes = r#"((?:\s(?:[^>"']|"[^"]*"|'[^']*')*)?)"#;
        Regex::new(&format!(
            r"(?is)<a{attributes}>(.*?)</a\s*>|<h3{attributes}>(.*?)</h3\s*>|(<dl{attributes}>)|(</dl\s*>)"
        ))
        .unwrap()
    });
    let mut found = Found::default();
    let mut open = vec![Place::shelf(OTHER)];
    let mut next: Option<Place> = None;
    for part in PARTS.captures_iter(text) {
        // The bottom one is never taken off.
        let here = open[open.len() - 1].clone();
        if let Some(title) = part.get(2) {
            if let Some(url) = attribute(&part[1], "href") {
                found.push(&here, &plain(title.as_str()), &url);
            }
        } else if let Some(name) = part.get(4) {
            let marked = |name| attribute(&part[3], name).is_some_and(|v| v == "true");
            next = Some(if marked("personal_toolbar_folder") {
                Place::default()
            } else if marked("unfiled_bookmarks_folder") {
                Place::shelf(OTHER)
            } else {
                here.enter(&plain(name.as_str()))
            });
        } else if part.get(5).is_some() {
            open.push(next.take().unwrap_or(here));
        } else if open.len() > 1 {
            open.pop();
        }
    }
    found
}

/// The file that browsers import and export, laid out like Chrome's: they read it line by line.
pub fn to_html(
    order: &[BarOrderRef],
    folders: &[BookmarkFolder],
    bookmarks: &[Bookmark],
) -> String {
    let mut html = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file.\n     \
         It will be read and overwritten.\n     DO NOT EDIT! -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n    \
         <DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks bar</H3>\n    <DL><p>\n",
    );
    let bar = bar_order(order, folders, bookmarks);
    write_entries(&mut html, &bar, 2, folders, bookmarks);
    html + "    </DL><p>\n</DL><p>\n"
}

fn write_entries(
    html: &mut String,
    entries: &[BarOrderRef],
    depth: usize,
    folders: &[BookmarkFolder],
    bookmarks: &[Bookmark],
) {
    let indent = "    ".repeat(depth);
    for entry in entries {
        if entry.folder {
            let Some(folder) = folders.iter().find(|f| f.id == entry.id) else {
                continue;
            };
            *html += &format!(
                "{indent}<DT><H3 ADD_DATE=\"{}\">{}</H3>\n{indent}<DL><p>\n",
                folder.created_at / 1000,
                encode(&folder.name)
            );
            let inside = folder_order(&folder.id, folders, bookmarks);
            write_entries(html, &inside, depth + 1, folders, bookmarks);
            *html += &format!("{indent}</DL><p>\n");
        } else if let Some(b) = bookmarks.iter().find(|b| b.id == entry.id) {
            *html += &format!(
                "{indent}<DT><A HREF=\"{}\" ADD_DATE=\"{}\">{}</A>\n",
                encode(&b.url),
                b.created_at / 1000,
                encode(&b.title)
            );
        }
    }
}

/// One line, because a line break in a name would hide the bookmark from line by line readers.
fn encode(text: &str) -> String {
    let text = text.replace(['\r', '\n'], " ");
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;").replace('"', "&quot;")
}

fn attribute(attributes: &str, name: &str) -> Option<String> {
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)([^\s=]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|(\S+))"#).unwrap()
    });
    let mut all = ATTRIBUTE.captures_iter(attributes);
    let found = all.find(|a| a[1].eq_ignore_ascii_case(name))?;
    let value = found.get(2).or(found.get(3)).or(found.get(4))?;
    Some(decode(value.as_str()))
}

/// The text of a piece of HTML, without its tags.
pub fn plain(html: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    decode(&TAG.replace_all(html, ""))
}

fn decode(text: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)&(?:#x([0-9a-f]+)|#([0-9]+)|(amp|lt|gt|quot|apos|nbsp));").unwrap()
    });
    let decoded = ENTITY.replace_all(text, |entity: &Captures| {
        if let Some(name) = entity.get(3) {
            let decoded = match name.as_str().to_ascii_lowercase().as_str() {
                "amp" => "&",
                "lt" => "<",
                "gt" => ">",
                "quot" => "\"",
                "apos" => "'",
                _ => " ", // nbsp
            };
            return decoded.to_string();
        }
        let code = match entity.get(1) {
            Some(hex) => u32::from_str_radix(hex.as_str(), 16),
            None => entity[2].parse(),
        };
        let decoded = code.ok().and_then(char::from_u32);
        decoded.map_or_else(|| entity[0].to_string(), String::from)
    });
    decoded.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(found: &Found) -> Vec<(String, &str, &str)> {
        let items = found.items.iter();
        items
            .map(|i| (i.folder.join(" > "), i.title.as_str(), i.url.as_str()))
            .collect()
    }

    fn rows<'a>(rows: &[(&str, &'a str, &'a str)]) -> Vec<(String, &'a str, &'a str)> {
        let rows = rows.iter();
        rows.map(|(folder, title, url)| (folder.replace('-', ""), *title, *url))
            .collect()
    }

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("ventus-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn write(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn chrome_file(url: &str) -> String {
        format!(
            r#"{{"roots":{{"bookmark_bar":{{"children":[{{"type":"url","name":"One","url":"{url}"}}]}}}}}}"#
        )
    }

    #[test]
    fn reads_chrome_with_folders_in_their_order() {
        let mut found = Found::default();
        let file = r#"{"roots":{
            "bookmark_bar":{"type":"folder","name":"Bookmarks bar","children":[
                {"type":"url","name":"","url":"https://icon.test/"},
                {"type":"folder","name":"Food","children":[
                    {"type":"url","name":"Eat","url":"https://EAT.test?utm_source=mail"},
                    {"type":"folder","name":"Recipes","children":[{"type":"url","name":"Pie","url":"http://pie.test/a?b=1"}]}]},
                {"type":"url","name":"Script","url":"javascript:alert(1)"},
                {"type":"url","name":"File","url":"file:///C:/x.html"},
                {"type":"url","name":"---","url":"http://bookmark.placeholder.url/"},
                {"type":"url","name":"Last","url":"https://last.test/"}]},
            "other":{"children":[
                {"type":"url","name":"Loose","url":"https://loose.test/"},
                {"type":"folder","name":"Work","children":[{"type":"url","name":"Job","url":"https://job.test/"}]}]},
            "synced":{"children":[{"type":"url","name":"Phone","url":"https://phone.test/"}]},
            "custom_root":{"speedDial":{"name":"Speed Dial","children":[{"type":"url","name":"Dial","url":"https://dial.test/"}]},
                "trash":{"name":"Trash","children":[{"type":"url","name":"Gone","url":"https://gone.test/"}]}},
            "workspaces_v2":{"children":[]}},"version":1}"#;
        read_chromium(file, &mut found).unwrap();
        assert_eq!(
            listed(&found),
            rows(&[
                ("-", "", "https://icon.test/"),
                ("Food", "Eat", "https://eat.test/"),
                ("Food > Recipes", "Pie", "http://pie.test/a?b=1"),
                ("-", "Last", "https://last.test/"),
                ("Other bookmarks", "Loose", "https://loose.test/"),
                ("Work", "Job", "https://job.test/"),
                ("Mobile bookmarks", "Phone", "https://phone.test/"),
                ("Speed Dial", "Dial", "https://dial.test/"),
            ])
        );
        assert_eq!(found.skipped, 2);
        assert!(read_chromium("not json", &mut Found::default()).is_err());
    }

    #[test]
    fn finds_every_profile_and_the_bookmarks_of_a_signed_in_account() {
        let (local, roaming) = (Folder::new(), Folder::new());
        let chrome = r"Google\Chrome\User Data";
        local.write(
            &format!(r"{chrome}\Local State"),
            r#"{"profile":{"info_cache":{"Default":{"name":"Home"},"Profile 1":{"name":"Work"}}}}"#,
        );
        local.write(
            &format!(r"{chrome}\Default\Bookmarks"),
            &chrome_file("https://a.test"),
        );
        local.write(
            &format!(r"{chrome}\Default\AccountBookmarks"),
            &chrome_file("https://b.test"),
        );
        local.write(
            &format!(r"{chrome}\Profile 1\AccountBookmarks"),
            &chrome_file("https://c.test"),
        );
        local.write(
            &format!(r"{chrome}\Profile 2\Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"children":[]}}}"#,
        );
        local.write(r"Microsoft\Edge\User Data\Default\Bookmarks", "{ damaged");
        // Older Opera: no folder for the profile.
        roaming.write(
            r"Opera Software\Opera Stable\Bookmarks",
            &chrome_file("https://o.test"),
        );
        let found = sources_in(&local.0, &roaming.0);
        let shown: Vec<_> = found
            .iter()
            .map(|s| (s.browser, s.profile.as_str(), s.count))
            .collect();
        assert_eq!(
            shown,
            [
                ("Google Chrome", "Home", 2),
                ("Google Chrome", "Work", 1),
                ("Opera", "", 1)
            ]
        );
        // As the browser itself writes the address of an open page.
        assert_eq!(
            read(&found[0].path).unwrap().items[0].url,
            "https://a.test/"
        );
    }

    #[test]
    fn reads_firefox_while_it_is_open() {
        let roaming = Folder::new();
        let profile = r"Mozilla\Firefox\Profiles\ab12.default-release";
        roaming.write(&format!(r"{profile}\prefs.js"), "");
        let path = roaming.0.join(profile);
        let firefox = Connection::open(path.join(FIREFOX_FILE)).unwrap();
        // What Firefox does: changes wait in the log, and nobody else may open the database.
        firefox
            .execute_batch(
                "PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT);
                CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER, parent INTEGER, position INTEGER, title TEXT, guid TEXT);
                INSERT INTO moz_places VALUES(1,'https://bar.test/'),(2,'https://deep.test/'),(3,'place:sort=8'),(4,'https://loose.test/'),(5,'https://second.test/');
                INSERT INTO moz_bookmarks VALUES
                    (1,2,NULL,0,0,'','root________'),
                    (2,2,NULL,1,0,'menu','menu________'),
                    (3,2,NULL,1,1,'toolbar','toolbar_____'),
                    (4,2,NULL,1,2,'tags','tags________'),
                    (5,2,NULL,1,3,'unfiled','unfiled_____'),
                    (6,1,5,3,2,'Second','a'),
                    (7,1,1,3,0,'Bar','b'),
                    (8,1,3,3,1,'Most visited','c'),
                    (9,2,NULL,2,0,'Dev','d'),
                    (10,2,NULL,9,0,'Docs','e'),
                    (11,1,2,10,0,NULL,'f'),
                    (12,3,NULL,3,3,NULL,'g'),
                    (13,2,NULL,4,0,'tag','h'),
                    (14,1,1,13,0,NULL,'i'),
                    (15,1,4,5,0,'Loose','j');",
            )
            .unwrap();
        let found = sources_in(&roaming.0, &roaming.0);
        assert_eq!((found[0].browser, found[0].count), ("Firefox", 4));
        let found = read(&found[0].path).unwrap();
        assert_eq!(
            listed(&found),
            rows(&[
                ("-", "Bar", "https://bar.test/"),
                ("-", "Second", "https://second.test/"),
                ("Dev > Docs", "", "https://deep.test/"),
                ("Other bookmarks", "Loose", "https://loose.test/"),
            ])
        );
        assert_eq!(found.skipped, 0);
    }

    #[test]
    fn reads_the_files_browsers_export() {
        let chrome = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks</H1>
<DL><p>
    <DT><H3 ADD_DATE="1" LAST_MODIFIED="2" PERSONAL_TOOLBAR_FOLDER="true">Bookmarks bar</H3>
    <DL><p>
        <DT><A HREF="https://a.test/?x=1&amp;y=2" ADD_DATE="1" ICON="data:image/png;base64,AA>A=">Tom &amp; Jerry&#39;s &lt;b&gt; caf&#xE9; 5 > 4</A>
        <DT><H3 ADD_DATE="1">Food</H3>
        <DL><p>
            <DT><H3>Recipes</H3>
            <DL><p>
                <DT><A HREF="https://pie.test/">Pie</A>
            </DL><p>
            <DT><A HREF="https://eat.test/">Eat</A>
        </DL><p>
        <DT><A HREF="javascript:alert('x')">Script</A>
        <DT><A HREF="https://last.test/">Last</A>
    </DL><p>
    <DT><A HREF="https://loose.test/">Loose</A>
    <DT><H3>Work</H3>
    <DL><p>
        <DT><A HREF="https://job.test/">Job</A>
    </DL><p>
</DL><p>"#;
        let found = read_html(chrome);
        assert_eq!(
            listed(&found),
            rows(&[
                (
                    "-",
                    "Tom & Jerry's <b> café 5 > 4",
                    "https://a.test/?x=1&y=2"
                ),
                ("Food > Recipes", "Pie", "https://pie.test/"),
                ("Food", "Eat", "https://eat.test/"),
                ("-", "Last", "https://last.test/"),
                ("Other bookmarks", "Loose", "https://loose.test/"),
                ("Work", "Job", "https://job.test/"),
            ])
        );
        assert_eq!(found.skipped, 1);

        // Firefox marks its other bookmarks. Lower case, single quotes and no closing tags also occur.
        let found = read_html(
            "<dl><dt><h3 unfiled_bookmarks_folder='true'>Other Bookmarks</h3><dl><dt><a href='https://x.test'>X</a><dd>A note\n<dt><a add_date=1 href=https://y.test/>AT&T</a></dl><hr><dt><a href='https://z.test/'><b>Z</b></a>",
        );
        assert_eq!(
            listed(&found),
            rows(&[
                ("Other bookmarks", "X", "https://x.test/"),
                ("Other bookmarks", "AT&T", "https://y.test/"),
                ("Other bookmarks", "Z", "https://z.test/"),
            ])
        );
    }

    #[test]
    fn a_file_without_bookmarks_is_refused() {
        let folder = Folder::new();
        folder.write("page.html", "<html><p>Hello</p></html>");
        assert!(read(&folder.0.join("page.html")).is_err());
        let missing = read(&folder.0.join("missing.html")).unwrap_err();
        assert!(missing
            .to_string()
            .starts_with("The bookmarks can't be read."));
    }

    #[test]
    fn what_a_folder_was_called_before_folders_had_folders() {
        let path = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let deep = path(&["Coll", "Trading Tools", "Broker", "VPS"]);
        let name = flat_name(&deep);
        assert_eq!(name, "Coll / Trading Tools / Broker / VPS");
    }

    #[test]
    fn an_exported_file_can_be_read_again() {
        let folder = |id: &str, name: &str| BookmarkFolder {
            id: id.into(),
            name: name.into(),
            parent_id: None,
            position: 0,
            created_at: 1_700_000_000_123,
            edited_at: 0,
        };
        let bookmark = |id: &str, url: &str, title: &str, folder: Option<&str>| Bookmark {
            id: id.into(),
            url: url.into(),
            title: title.into(),
            favicon: None,
            folder_id: folder.map(String::from),
            position: 0,
            created_at: 1_700_000_000_123,
            icon_only: false,
            edited_at: 0,
        };
        let mut folders = [
            folder("f", "R&D <\"new\">"),
            folder("e", "Empty"),
            folder("d", "Deep"),
        ];
        folders[2].parent_id = Some("f".into());
        folders[2].position = 1;
        let mut bookmarks = [
            bookmark(
                "a",
                "https://a.test/?x=1&copy=2&q=\"é\"",
                "Tom &amp; \"Jerry\"\n<b>é日本",
                None,
            ),
            bookmark("b", "https://b.test/", "", Some("f")),
            bookmark("c", "https://after.test/", "After", Some("f")),
            bookmark("i", "https://in.test/", "In", Some("d")),
        ];
        bookmarks[2].position = 2;
        let first = BarOrderRef {
            id: "f".into(),
            folder: true,
        };
        let html = to_html(&[first], &folders, &bookmarks);
        assert!(html.contains("ADD_DATE=\"1700000000\""));
        assert!(
            html.find("R&amp;D") < html.find("a.test"),
            "keeps the order of the bar"
        );
        let item = |folder: &[&str], title: &str, url: &str| Item {
            folder: folder.iter().map(|name| name.to_string()).collect(),
            title: title.into(),
            url: url.into(),
        };
        let read = read_html(&html);
        assert_eq!(read.skipped, 0);
        assert_eq!(
            read.items,
            [
                item(&["R&D <\"new\">"], "", "https://b.test/"),
                item(&["R&D <\"new\">", "Deep"], "In", "https://in.test/"),
                item(&["R&D <\"new\">"], "After", "https://after.test/"),
                item(
                    &[],
                    "Tom &amp; \"Jerry\" <b>é日本",
                    "https://a.test/?x=1&copy=2&q=%22%C3%A9%22"
                ),
            ]
        );
    }
}
