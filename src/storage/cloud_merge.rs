//! Joins this device's bookmarks and history with the copy in the cloud. The newest edit wins, and
//! whatever was deleted leaves a marker, so an old copy on another device cannot bring it back.
//!
//! Both uploads and downloads go through the same merge. An upload only replaces the copy it was
//! merged with, so two devices saving in the same moment cannot undo each other (cloud/engine.rs).
//! Ventus for Android has the same rules in CloudMerge.kt. Change both together.
//!
//! Older versions of Ventus read these same documents: they ignore what they do not know, and skip
//! history lines without an address.
use super::{
    repositories::{self, Bookmark, BookmarkFolder, HistoryEntry, HISTORY_LIMIT},
    settings_store,
};
use crate::ui::events::BarOrderRef;
use crate::utils::url::{is_valid_url, web_address};
use anyhow::Result;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{hash_map::Entry, BTreeMap, HashMap, HashSet};

const BAR_KEY: &str = "bookmark_bar_order";
const BAR_TIME_KEY: &str = "bookmark_bar_order_at";
const ACCOUNT_KEY: &str = "sync_account";
/// The last visit from before another account took over. Up to there the history belongs to this
/// computer only. IDs are never used twice, so no clock can move this.
const HISTORY_AFTER_KEY: &str = "sync_history_after";
/// A device that was away for longer than this can bring back old deletions.
const KEEP_DELETIONS_MS: i64 = 365 * 24 * 60 * 60 * 1000;
/// A record in the cloud holds 1 MiB at most, so long addresses count too.
const MOST_HISTORY_BYTES: usize = 600_000;
/// Bookmarks have no limit of their own. Past this many bytes the account refuses the record.
pub const MOST_BOOKMARK_BYTES: usize = 1_040_000;
/// Visits that travel with the open tabs until this many are waiting. Then the whole history goes up.
pub const LIVE_VISITS: usize = 40;
const DEVICE_KEY: &str = "sync_device";
const MOST_TABS: usize = 200;
const MOST_TAB_BYTES: usize = 120_000;
const LONGEST_TITLE: usize = 200;
const LONGEST_URL: usize = 2000;
const FORGET_DEVICE_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const RESTATE_MS: i64 = 24 * 60 * 60 * 1000;
/// About 70 bytes each, so they fit in the record beside the visits. chrome.html warns past this.
const MAX_HISTORY_DELETIONS: usize = 4000;
const DEVICE_NAMES_KEY: &str = "device_names";
const LONGEST_DEVICE_ID: usize = 64;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Bar {
    order: Vec<BarOrderRef>,
    at: i64,
}

#[derive(Default, Serialize)]
struct Bookmarks {
    bookmarks: Vec<Bookmark>,
    folders: Vec<BookmarkFolder>,
    /// Folder id, or `bookmark_key`, to when it was deleted.
    deleted: BTreeMap<String, i64>,
    bar: Bar,
}

/// Reads what it can, so one odd item does not cost the rest.
fn list<T: DeserializeOwned>(value: &Value) -> Vec<T> {
    let items = value.as_array().into_iter().flatten();
    items.filter_map(|item| T::deserialize(item).ok()).collect()
}

impl Bookmarks {
    fn parse(json: &str) -> Self {
        let v: Value = serde_json::from_str(json).unwrap_or_default();
        let mut bookmarks: Vec<Bookmark> = list(&v["bookmarks"]);
        for b in &mut bookmarks {
            if let Some(url) = web_address(&b.url) {
                b.url = url;
            }
        }
        Self {
            bookmarks,
            folders: list(&v["folders"]),
            deleted: BTreeMap::deserialize(&v["deleted"]).unwrap_or_default(),
            bar: Bar::deserialize(&v["bar"]).unwrap_or_default(),
        }
    }

    fn load(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare("SELECT key, deleted_at FROM bookmark_deletions")?;
        let deleted = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(Self {
            bookmarks: repositories::list_bookmarks(conn)?,
            folders: repositories::list_bookmark_folders(conn)?,
            deleted: deleted.collect::<rusqlite::Result<_>>()?,
            bar: Bar {
                order: saved_bar_order(conn)?,
                at: settings_store::get(conn, BAR_TIME_KEY)?.unwrap_or(0),
            },
        })
    }

    fn save(&self, tx: &Connection) -> Result<()> {
        tx.execute_batch(
            "DELETE FROM bookmarks; DELETE FROM bookmark_folders; DELETE FROM bookmark_deletions;",
        )?;
        for f in &self.folders {
            tx.execute(
                "INSERT INTO bookmark_folders(id, name, parent_id, position, created_at, edited_at) VALUES(?1,?2,?3,?4,?5,?6)",
                params![f.id, f.name, f.parent_id, f.position, f.created_at, f.edited_at],
            )?;
        }
        for b in &self.bookmarks {
            tx.execute(
                "INSERT INTO bookmarks(id, url, title, favicon, folder_id, position, created_at, icon_only, edited_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![b.id, b.url, b.title, b.favicon, b.folder_id, b.position, b.created_at, b.icon_only, b.edited_at],
            )?;
        }
        for (key, at) in &self.deleted {
            tx.execute(
                "INSERT INTO bookmark_deletions(key, deleted_at) VALUES(?1,?2)",
                params![key, at],
            )?;
        }
        settings_store::set(tx, BAR_KEY, &self.bar.order)?;
        settings_store::set(tx, BAR_TIME_KEY, &self.bar.at)
    }

    /// The same whatever order the items are listed in.
    fn sorted(mut self) -> Value {
        self.bookmarks.sort_by(|a, b| a.id.cmp(&b.id));
        self.folders.sort_by(|a, b| a.id.cmp(&b.id));
        json!(self)
    }

    /// Takes in the other copy. Where neither side has an edit time, this side stays as it is.
    fn merge(&mut self, mut other: Self, now: i64) {
        // Positions only mean something together, so the newest order wins as a whole.
        let reordered = other.bar.at > self.bar.at;
        for (key, at) in other.deleted {
            let mine = self.deleted.entry(key).or_default();
            *mine = at.max(*mine);
        }
        self.deleted.retain(|_, at| *at > now - KEEP_DELETIONS_MS);

        // Nobody takes over a new parent, so a folder keeps the one it was made with.
        // `move_bookmark_items` says how it still moves.
        for theirs in other.folders {
            match self.folders.iter_mut().find(|f| f.id == theirs.id) {
                Some(mine) => {
                    if reordered {
                        mine.position = theirs.position;
                    }
                    // Added again after a deletion, or on two devices apart: all settle on one time.
                    mine.created_at = mine.created_at.max(theirs.created_at);
                    if theirs.edited_at > mine.edited_at {
                        mine.name = theirs.name;
                        mine.edited_at = theirs.edited_at;
                    }
                }
                None if theirs.id.is_empty() => {}
                None => self.folders.push(theirs),
            }
        }

        for mut theirs in other.bookmarks {
            // Synced data is remote input: no javascript:, file: or neura: bookmarks.
            if theirs.id.is_empty() || !is_valid_url(&theirs.url) {
                continue;
            }
            theirs.favicon = theirs.favicon.filter(|url| is_valid_url(url));
            let same_id = self.bookmarks.iter().position(|b| b.id == theirs.id);
            let found = same_id.or_else(|| self.bookmarks.iter().position(|b| b.url == theirs.url));
            let Some(found) = found else {
                self.bookmarks.push(theirs);
                continue;
            };
            let mine = &mut self.bookmarks[found];
            if mine.url != theirs.url {
                continue;
            }
            if reordered {
                mine.position = theirs.position;
            }
            mine.created_at = mine.created_at.max(theirs.created_at);
            if theirs.edited_at > mine.edited_at {
                mine.title = theirs.title;
                mine.folder_id = theirs.folder_id;
                mine.icon_only = theirs.icon_only;
                mine.edited_at = theirs.edited_at;
            } else if theirs.edited_at == mine.edited_at {
                // Neither copy is newer. Every device has to choose the same folder, and a copy in a
                // folder says more than one in none.
                mine.folder_id = mine.folder_id.take().max(theirs.folder_id);
            }
            if mine.favicon.is_none() {
                mine.favicon = theirs.favicon;
            }
            // Bookmarked on two devices apart: both settle on one id, as the bar order needs it.
            if mine.id != theirs.id {
                let (keep, old) = if mine.id < theirs.id {
                    (mine.id.clone(), theirs.id)
                } else {
                    (theirs.id, mine.id.clone())
                };
                mine.id = keep.clone();
                for entry in self.bar.order.iter_mut().chain(&mut other.bar.order) {
                    if entry.id == old {
                        entry.id = keep.clone();
                    }
                }
            }
        }

        let deleted = &self.deleted;
        let alive = |key: &str, created: i64, edited: i64| {
            deleted.get(key).is_none_or(|at| created.max(edited) > *at)
        };
        self.folders
            .retain(|f| alive(&f.id, f.created_at, f.edited_at));
        self.bookmarks
            .retain(|b| alive(&bookmark_key(&b.url), b.created_at, b.edited_at));
        let folders: HashSet<&str> = self.folders.iter().map(|f| f.id.as_str()).collect();
        for b in &mut self.bookmarks {
            if b.folder_id
                .as_ref()
                .is_some_and(|id| !folders.contains(id.as_str()))
            {
                b.folder_id = None;
            }
        }
        if reordered {
            self.bar = other.bar;
        }
    }

    fn json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Stands for a deleted bookmark without keeping its address.
pub fn bookmark_key(url: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

/// This device's bookmarks as they go to the cloud, before `merge_bookmarks`.
pub fn bookmarks_json(conn: &Connection) -> Result<String> {
    Ok(Bookmarks::load(conn)?.json())
}

/// What to upload: this device's copy with whatever is newer in the cloud. None when the cloud has
/// it all.
pub fn merge_bookmarks(local: &str, cloud: &str) -> Option<String> {
    let mut merged = Bookmarks::parse(local);
    merged.merge(
        Bookmarks::parse(cloud),
        chrono::Utc::now().timestamp_millis(),
    );
    let json = merged.json();
    (merged.sorted() != Bookmarks::parse(cloud).sorted()).then_some(json)
}

pub fn apply_bookmarks(conn: &Connection, cloud: &str) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let mut merged = Bookmarks::load(&tx)?;
    let before = merged.json();
    merged.merge(
        Bookmarks::parse(cloud),
        chrono::Utc::now().timestamp_millis(),
    );
    if merged.json() != before {
        merged.save(&tx)?;
    }
    Ok(tx.commit()?)
}

/// What lies right in one folder, from top to bottom. `bmChildren()` in chrome.html shows the same.
pub fn folder_order(
    folder: &str,
    folders: &[BookmarkFolder],
    bookmarks: &[Bookmark],
) -> Vec<BarOrderRef> {
    let inner = folders
        .iter()
        .filter(|f| f.parent_id.as_deref() == Some(folder));
    let pages = bookmarks
        .iter()
        .filter(|b| b.folder_id.as_deref() == Some(folder));
    let mut inside: Vec<(i32, bool, &String)> = inner
        .map(|f| (f.position, true, &f.id))
        .chain(pages.map(|b| (b.position, false, &b.id)))
        .collect();
    inside.sort_by_key(|(position, is_folder, _)| (*position, !is_folder));
    let refs = inside.into_iter().map(|(_, folder, id)| BarOrderRef {
        id: id.clone(),
        folder,
    });
    refs.collect()
}

/// Everything on the bookmarks bar from left to right: the saved order, then what it does not list
/// yet. A folder whose parent is gone is here too. `computeBarEntries()` in chrome.html shows the
/// same.
pub fn bar_order(
    saved: &[BarOrderRef],
    folders: &[BookmarkFolder],
    bookmarks: &[Bookmark],
) -> Vec<BarOrderRef> {
    let loose = bookmarks.iter().filter(|b| b.folder_id.is_none());
    let ids: HashSet<&str> = folders.iter().map(|f| f.id.as_str()).collect();
    let inside = |f: &&BookmarkFolder| {
        f.parent_id
            .as_ref()
            .is_some_and(|p| ids.contains(p.as_str()))
    };
    let on_bar: Vec<(&str, bool)> = folders
        .iter()
        .filter(|f| !inside(f))
        .map(|f| (f.id.as_str(), true))
        .chain(loose.map(|b| (b.id.as_str(), false)))
        .collect();
    let known: HashSet<(&str, bool)> = on_bar.iter().copied().collect();
    let saved = saved.iter().map(|entry| (entry.id.as_str(), entry.folder));
    let mut seen = HashSet::new();
    saved
        .filter(|entry| known.contains(entry))
        .chain(on_bar.iter().copied())
        .filter(|entry| seen.insert(*entry))
        .map(|(id, folder)| BarOrderRef {
            id: id.to_string(),
            folder,
        })
        .collect()
}

pub fn saved_bar_order(conn: &Connection) -> Result<Vec<BarOrderRef>> {
    Ok(settings_store::get(conn, BAR_KEY)?.unwrap_or_default())
}

pub fn save_bar_order(conn: &Connection, order: &[BarOrderRef]) -> Result<()> {
    settings_store::set(conn, BAR_KEY, &order)?;
    note_order_changed(conn)
}

pub fn note_order_changed(conn: &Connection) -> Result<()> {
    let last: i64 = settings_store::get(conn, BAR_TIME_KEY)?.unwrap_or(0);
    let now = chrono::Utc::now().timestamp_millis();
    settings_store::set(conn, BAR_TIME_KEY, &now.max(last + 1))
}

/// Deletions, the bar order and the names of the other devices belong to one account. Without this,
/// signing in to another one would delete its bookmarks and history too, and name devices it never had.
/// The first account gets the history that is here. A later one gets only what is visited from now on.
pub fn use_account(conn: &Connection, uid: &str) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let before = settings_store::get::<String>(&tx, ACCOUNT_KEY)?;
    if before.as_deref() == Some(uid) {
        return Ok(());
    }
    tx.execute_batch(
        "DELETE FROM bookmark_deletions; DELETE FROM history_deletions; DELETE FROM password_deletions;",
    )?;
    // Nothing that stays here waits for upload.
    tx.execute("UPDATE history SET synced = ?1", [before.is_some()])?;
    if before.is_some() {
        let last: i64 = tx.query_row("SELECT IFNULL(MAX(id), 0) FROM history", [], |r| r.get(0))?;
        settings_store::set(&tx, HISTORY_AFTER_KEY, &last)?;
    }
    settings_store::delete(&tx, BAR_TIME_KEY)?;
    settings_store::delete(&tx, DEVICE_NAMES_KEY)?;
    settings_store::set(&tx, ACCOUNT_KEY, &uid)?;
    Ok(tx.commit()?)
}

/// False in a window that is still signed in to the account before.
pub fn is_account(conn: &Connection, uid: &str) -> bool {
    matches!(settings_store::get::<String>(conn, ACCOUNT_KEY), Ok(Some(now)) if now == uid)
}

/// True once another account took over, from any window.
pub fn is_replaced(conn: &Connection, uid: &str) -> bool {
    matches!(settings_store::get::<String>(conn, ACCOUNT_KEY), Ok(Some(now)) if now != uid)
}

fn history_after(conn: &Connection) -> Result<i64> {
    Ok(settings_store::get(conn, HISTORY_AFTER_KEY)?.unwrap_or(0))
}

/// The newest visits, without those from before another account took over.
fn account_history(conn: &Connection) -> Result<Vec<HistoryEntry>> {
    repositories::list_history_after(conn, history_after(conn)?, HISTORY_LIMIT as usize)
}

/// A deletion is a span of time, from the first moment up to but not including the second. It says
/// nothing about which pages were deleted.
type Span = (i64, i64);

#[derive(Default)]
struct History {
    names: BTreeMap<String, DeviceName>,
    entries: Vec<HistoryEntry>,
    deleted: Vec<Span>,
}

impl History {
    fn parse(json: &str) -> Self {
        let v: Value = serde_json::from_str(json).unwrap_or_default();
        let span = |line: &Value| Some((line["visited_at"].as_i64()?, line["until"].as_i64()?));
        let mut entries: Vec<HistoryEntry> = list(&v);
        for e in entries
            .iter_mut()
            .filter(|e| e.device.len() > LONGEST_DEVICE_ID)
        {
            e.device.clear();
        }
        let mut names = BTreeMap::new();
        for line in v.as_array().into_iter().flatten() {
            if let (Some(id), Some(label)) = (line["device"].as_str(), line["device_name"].as_str())
            {
                let platform = line["platform"].as_str().unwrap_or_default();
                if let Some(label) = DeviceName::read(id, label, platform) {
                    if names.len() < 64 {
                        names.insert(id.to_owned(), label);
                    }
                }
            }
        }
        Self {
            names,
            entries,
            deleted: v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(span)
                .collect(),
        }
    }

    /// Which visits and deletions it has, whatever their order or titles.
    fn outline(&self) -> (HashSet<(String, i64)>, HashSet<Span>) {
        let visits = self.entries.iter().filter(|e| !e.url.is_empty());
        (
            visits.map(|e| (e.url.clone(), e.visited_at)).collect(),
            self.deleted.iter().copied().collect(),
        )
    }

    fn json(&self) -> String {
        let mut room = MOST_HISTORY_BYTES;
        let entries = self.entries.iter().take(HISTORY_LIMIT as usize);
        // Ventus Mobile counts the longer form, and both have to stop at the same visit. Lines from
        // the account are short already, so with very long addresses it can differ by a few visits.
        let entries = entries.take_while(|e| {
            room = room.saturating_sub(json!(e).to_string().len());
            room > 0
        });
        // Every save sends this to all devices, so it has only what they read. Ventus 1.0.48 skips a
        // line without an id.
        let mut labeled = HashSet::new();
        let entries = entries.map(|e| {
            let title: String = e.title.chars().take(LONGEST_TITLE).collect();
            let mut line =
                json!({"id": 0, "url": e.url, "title": title, "visited_at": e.visited_at});
            if !e.device.is_empty() {
                line["device"] = json!(e.device);
                if let Some(label) = self
                    .names
                    .get(&e.device)
                    .filter(|_| labeled.len() < 64 && labeled.insert(&e.device))
                {
                    line["device_name"] = json!(label.name);
                    line["platform"] = json!(label.platform);
                }
            }
            line
        });
        let deleted = self.deleted.iter().map(
            |(from, until)| json!({"id": 0, "url": "", "title": "", "visited_at": from, "until": until}),
        );
        Value::from_iter(entries.chain(deleted)).to_string()
    }

    fn merge(&mut self, other: Self, now: i64) {
        for (id, label) in other.names {
            self.names.entry(id).or_insert(label);
        }
        let theirs = other.deleted.into_iter();
        // A clock that runs ahead must not delete what is visited later.
        self.deleted
            .extend(theirs.map(|(from, until)| (from, until.min(now + 1))));
        self.deleted = join_spans(std::mem::take(&mut self.deleted));
        let mut seen: HashMap<(String, i64), usize> = HashMap::new();
        for (at, e) in self.entries.iter().enumerate() {
            seen.entry((e.url.clone(), e.visited_at)).or_insert(at);
        }
        for e in other.entries {
            if !is_valid_url(&e.url) {
                continue;
            }
            match seen.entry((e.url.clone(), e.visited_at)) {
                // An older Ventus saves the history without the devices.
                Entry::Occupied(at) => {
                    let mine = &mut self.entries[*at.get()];
                    if mine.device.is_empty() {
                        mine.device = e.device;
                    }
                }
                Entry::Vacant(new) => {
                    new.insert(self.entries.len());
                    self.entries.push(e);
                }
            }
        }
        let deleted = &self.deleted;
        self.entries.retain(|e| {
            let gone = |(from, until): &Span| (*from..*until).contains(&e.visited_at);
            !deleted.iter().any(gone)
        });
        self.entries
            .sort_by_key(|e| std::cmp::Reverse(e.visited_at));
    }
}

fn join_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|(from, until)| from < until);
    spans.sort_unstable();
    let mut joined: Vec<Span> = Vec::new();
    for (from, until) in spans {
        match joined.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(until),
            _ => joined.push((from, until)),
        }
    }
    // Lets go of the oldest single visits first. Whole days and "clear all" stay.
    let mut extra = joined.len().saturating_sub(MAX_HISTORY_DELETIONS);
    joined.retain(|(from, until)| {
        let drop = extra > 0 && until - from == 1;
        extra -= usize::from(drop);
        !drop
    });
    joined
}

fn history_deletions(conn: &Connection) -> Result<Vec<Span>> {
    let mut stmt = conn.prepare("SELECT start_ms, end_ms FROM history_deletions")?;
    let spans = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(spans.collect::<rusqlite::Result<_>>()?)
}

/// Remembers that the visits from `start` up to `end` were deleted here.
pub fn note_history_deleted(conn: &Connection, start: i64, end: i64) -> Result<()> {
    // "Today" ends at midnight, but later visits of today are not deleted.
    let end = end.min(chrono::Utc::now().timestamp_millis() + 1);
    if start < end {
        conn.execute(
            "INSERT OR IGNORE INTO history_deletions(start_ms, end_ms) VALUES(?1,?2)",
            params![start, end],
        )?;
    }
    Ok(())
}

pub fn history_json(conn: &Connection) -> Result<String> {
    let mut names = device_names(conn);
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        names.insert(
            device_id(conn),
            DeviceName {
                name,
                platform: "windows".into(),
            },
        );
    }
    let history = History {
        names,
        entries: account_history(conn)?,
        deleted: join_spans(history_deletions(conn)?),
    };
    Ok(history.json())
}

/// None when the cloud has it all.
pub fn merge_history(local: &str, cloud: &str) -> Option<String> {
    let mut merged = History::parse(local);
    merged.entries.retain(|e| is_valid_url(&e.url));
    merged.merge(History::parse(cloud), chrono::Utc::now().timestamp_millis());
    let json = merged.json();
    (History::parse(&json).outline() != History::parse(cloud).outline()).then_some(json)
}

/// Up to when the uploaded history reaches.
pub fn newest_visit(history: &str) -> i64 {
    let entries = History::parse(history).entries;
    entries.iter().map(|e| e.visited_at).max().unwrap_or(0)
}

/// These visits no longer have to travel with the open tabs.
pub fn mark_history_synced(conn: &Connection, until: i64) -> Result<()> {
    conn.execute(
        "UPDATE history SET synced = 1 WHERE synced = 0 AND visited_at <= ?1",
        [until],
    )?;
    Ok(())
}

/// Returns the addresses whose visits another device deleted.
pub fn apply_history(conn: &Connection, cloud: &str) -> Result<Vec<String>> {
    // All in one transaction: a commit per row froze the window for seconds.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let entries = account_history(&tx)?;
    let known: HashMap<(String, i64), String> = entries
        .iter()
        .map(|e| ((e.url.clone(), e.visited_at), e.device.clone()))
        .collect();
    let incoming = History::parse(cloud);
    if !incoming.names.is_empty() {
        let mut names = device_names(&tx);
        let mine = device_id(&tx);
        let before = names.len();
        for (id, label) in &incoming.names {
            if *id != mine && names.len() < 256 {
                names.entry(id.clone()).or_insert_with(|| label.clone());
            }
        }
        if names.len() != before {
            settings_store::set(&tx, DEVICE_NAMES_KEY, &names)?;
        }
    }
    let mut merged = History {
        names: Default::default(),
        entries,
        deleted: history_deletions(&tx)?,
    };
    merged.merge(incoming, chrono::Utc::now().timestamp_millis());
    let mut gone = Vec::new();
    // What this account deleted says nothing about the visits from before it.
    let after = history_after(&tx)?;
    tx.execute("DELETE FROM history_deletions", [])?;
    for (start, end) in &merged.deleted {
        gone.extend(repositories::delete_history_range(
            &tx, *start, *end, after,
        )?);
        tx.execute(
            "INSERT INTO history_deletions(start_ms, end_ms) VALUES(?1,?2)",
            params![start, end],
        )?;
    }
    let mut inserted = 0;
    for e in merged.entries.iter().take(HISTORY_LIMIT as usize) {
        if let Some(device) = known.get(&(e.url.clone(), e.visited_at)) {
            if *device != e.device {
                tx.execute(
                    "UPDATE history SET device = ?1 WHERE url = ?2 AND visited_at = ?3 AND device = ''",
                    params![e.device, e.url, e.visited_at],
                )?;
            }
            continue;
        }
        // `known` ends at the newest 1,000 of this account. This computer can have the visit further
        // back, or from before the account.
        inserted += tx.execute(
            "INSERT INTO history(url, title, workspace_id, visited_at, device, synced)
             SELECT ?1,?2,?3,?4,?5,1
             WHERE NOT EXISTS (SELECT 1 FROM history WHERE url = ?1 AND visited_at = ?4)",
            params![e.url, e.title, e.workspace_id, e.visited_at, e.device],
        )?;
    }
    tx.commit()?;
    tracing::info!(target: "ventus::sync", inserted, deleted = gone.len(), "cloud history merged");
    Ok(gone)
}

/// A tab that is open on one of the person's devices.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    pub favicon: Option<String>,
    pub pinned: bool,
    pub last_active_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Visit {
    url: String,
    title: String,
    visited_at: i64,
}

/// What a device shows the others. Its open tabs and its latest visits travel together, so opening
/// a page costs one upload. Every device writes only its own entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    #[serde(skip_deserializing)]
    pub id: String,
    pub name: String,
    pub platform: String,
    pub updated_at: i64,
    pub tabs: Vec<SavedTab>,
    #[serde(skip_serializing)]
    visits: Vec<Visit>,
}

/// Every other device in the synced record. It is remote input: web addresses only.
pub fn other_devices(conn: &Connection, cloud: &str) -> Vec<Device> {
    let mine = device_id(conn);
    let root: Value = serde_json::from_str(cloud).unwrap_or_default();
    let entries = root["devices"].as_object().into_iter().flatten();
    let mut devices: Vec<Device> = entries
        .filter(|(id, _)| **id != mine)
        .filter_map(|(id, entry)| {
            let mut device = Device::deserialize(entry).ok()?;
            device.id = id.clone();
            device.tabs.retain(|tab| is_valid_url(&tab.url));
            device.tabs.truncate(MOST_TABS);
            for tab in &mut device.tabs {
                tab.favicon = tab.favicon.take().filter(|url| is_valid_url(url));
            }
            Some(device)
        })
        .collect();
    devices.sort_by_key(|device| std::cmp::Reverse(device.updated_at));
    devices
}

/// The visits that came with the other devices' tabs, in the form `apply_history` reads.
pub fn visits_of(devices: &[Device]) -> String {
    let visits = devices
        .iter()
        .flat_map(|device| device.visits.iter().map(move |visit| (device, visit)));
    let lines = visits.map(|(device, v)| {
        json!({"id": 0, "url": v.url, "title": v.title, "visited_at": v.visited_at, "device": device.id})
    });
    Value::from_iter(lines).to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceName {
    pub name: String,
    pub platform: String,
}

impl DeviceName {
    /// None without a usable id and name. All three come from the account.
    fn read(id: &str, name: &str, platform: &str) -> Option<Self> {
        let name: String = name.trim().chars().take(80).collect();
        if id.is_empty() || id.len() > LONGEST_DEVICE_ID || name.is_empty() {
            return None;
        }
        let platform = platform.chars().take(16).collect();
        Some(Self { name, platform })
    }
}

/// The names of the other devices, by id. The account forgets a device after a while, but its visits
/// stay in the history.
pub fn device_names(conn: &Connection) -> BTreeMap<String, DeviceName> {
    settings_store::get(conn, DEVICE_NAMES_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn remember_devices(conn: &Connection, devices: &[Device]) -> Result<()> {
    let mut names = device_names(conn);
    let before = names.clone();
    for device in devices {
        if let Some(label) = DeviceName::read(&device.id, &device.name, &device.platform) {
            names.insert(device.id.clone(), label);
        }
    }
    if names != before {
        settings_store::set(conn, DEVICE_NAMES_KEY, &names)?;
    }
    Ok(())
}

pub fn device_id(conn: &Connection) -> String {
    if let Ok(Some(id)) = settings_store::get::<String>(conn, DEVICE_KEY) {
        return id;
    }
    let id = uuid::Uuid::new_v4().to_string();
    // Two windows can start together. Only the winner creates an installation ID.
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings(key,value) VALUES(?1,?2)",
        params![DEVICE_KEY, json!(id).to_string()],
    );
    if let Ok(Some(winner)) = settings_store::get(conn, DEVICE_KEY) {
        return winner;
    }
    // What is saved cannot be read. Without this, every call would return another ID.
    let _ = settings_store::set(conn, DEVICE_KEY, &id);
    id
}

/// How many visits are not in the synced history yet.
pub fn waiting_visits(conn: &Connection) -> usize {
    conn.query_row("SELECT COUNT(*) FROM history WHERE synced = 0", [], |r| {
        r.get::<_, i64>(0)
    })
    .unwrap_or(0) as usize
}

/// This device's entry, for `merge_tabs`. `tabs` and `visits` are off when the person keeps them here.
/// `force` checks the full list so that removals propagate even at startup.
pub fn device_json(
    conn: &Connection,
    name: &str,
    tabs: Option<Vec<SavedTab>>,
    visits: bool,
    force: bool,
) -> String {
    let id = device_id(conn);
    if tabs.is_none() && !visits {
        return json!({"id": id}).to_string();
    }
    let short = |text: &str| text.chars().take(LONGEST_TITLE).collect::<String>();
    let mut tabs = tabs.unwrap_or_default();
    tabs.retain(|tab| is_valid_url(&tab.url) && tab.url.len() <= LONGEST_URL);
    tabs.sort_by_key(|tab| std::cmp::Reverse(tab.last_active_at));
    tabs.truncate(MOST_TABS);
    let mut room = MOST_TAB_BYTES;
    tabs.retain_mut(|tab| {
        tab.title = short(&tab.title);
        tab.favicon = tab
            .favicon
            .take()
            .filter(|url| is_valid_url(url) && url.len() <= LONGEST_URL);
        let size =
            tab.url.len() + tab.title.len() + tab.favicon.as_ref().map_or(0, String::len) + 100;
        let fits = size <= room;
        room = room.saturating_sub(size);
        fits
    });
    let visits: Vec<Visit> = visits
        .then(|| {
            let mut stmt = conn.prepare_cached(
                "SELECT url, title, visited_at FROM history WHERE synced = 0 AND device = ?2 ORDER BY visited_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![LIVE_VISITS as i64,id], |row| {
                Ok(Visit { url: row.get(0)?, title: row.get(1)?, visited_at: row.get(2)? })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .and_then(|visits| visits.ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|v| is_valid_url(&v.url) && v.url.len() <= LONGEST_URL)
        .map(|v| Visit { title: short(&v.title), ..v })
        .collect();
    json!({"id": id, "force": force, "entry": {
        "name": name,
        "platform": "windows",
        "updated_at": chrono::Utc::now().timestamp_millis(),
        "tabs": tabs,
        "visits": visits,
    }})
    .to_string()
}

/// Puts this device's entry in the synced record. None when it shows the same already: a title that
/// blinks or a tab that is only looked at is not worth an upload.
pub fn merge_tabs(local: &str, cloud: &str) -> Option<String> {
    let local: Value = serde_json::from_str(local).ok()?;
    let id = local["id"].as_str()?;
    let entry = &local["entry"];
    let mut root: Value = serde_json::from_str(cloud).unwrap_or_default();
    if !root["devices"].is_object() {
        root = json!({"devices": {}});
    }
    let devices = root["devices"].as_object_mut()?;
    let old = devices.get(id).cloned();
    if entry.is_null() && old.is_none() {
        return None;
    }
    let now = chrono::Utc::now().timestamp_millis();
    if let Some(old) = old.as_ref().filter(|_| !entry.is_null()) {
        let shown = |device: &Value| -> (Value, HashSet<(String, bool, bool)>) {
            let tabs: Vec<SavedTab> = list(&device["tabs"]);
            let tabs = tabs
                .into_iter()
                .map(|tab| (tab.url, tab.pinned, tab.title.is_empty()));
            (device["name"].clone(), tabs.collect())
        };
        let visits = |device: &Value| -> HashSet<(String, i64)> {
            let visits: Vec<Visit> = list(&device["visits"]);
            visits.into_iter().map(|v| (v.url, v.visited_at)).collect()
        };
        let recent = now - old["updated_at"].as_i64().unwrap_or(0) < RESTATE_MS;
        // Visits that moved into the synced history may stay listed here until the next upload.
        // Startup and deletions request a full comparison. A fresh timestamp alone
        // should not cause a write and a download by every listening device.
        let same = if local["force"] == true {
            ["name", "platform", "tabs", "visits"]
                .iter()
                .all(|&key| entry[key] == old[key])
        } else {
            visits(entry).is_subset(&visits(old)) && shown(entry) == shown(old)
        };
        if recent && same {
            return None;
        }
    }
    devices.retain(|_, device| device["updated_at"].as_i64().unwrap_or(0) > now - FORGET_DEVICE_MS);
    if entry.is_null() {
        devices.remove(id);
    } else {
        devices.insert(id.to_string(), entry.clone());
    }
    Some(root.to_string())
}

/// Whether no other device shows itself in the synced record.
pub fn is_alone(local: &str, cloud: &str) -> bool {
    let local: Value = serde_json::from_str(local).unwrap_or_default();
    let root: Value = serde_json::from_str(cloud).unwrap_or_default();
    let mut devices = root["devices"].as_object().into_iter().flatten();
    !devices.any(|(id, _)| local["id"] != id.as_str())
}

/// Settings go up when they changed here after the cloud's copy was saved.
pub fn merge_settings(local: &str, cloud: &str) -> Option<String> {
    let rev = |json: &str| {
        let settings: Value = serde_json::from_str(json).unwrap_or_default();
        settings["settings_rev"].as_i64()
    };
    (rev(local) > rev(cloud)).then(|| local.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use repositories::*;

    // The Android half runs between these two phases, using only the local emulators.
    #[tokio::test]
    #[ignore = "needs the database stand-in and the Android history test"]
    async fn android_history_round_trip() {
        use crate::cloud::{auth, config, sync};
        let Ok(dir) = std::env::var("VENTUS_HISTORY_EXCHANGE") else {
            return;
        };
        assert_eq!(config::database(), "http://127.0.0.1:8380");
        assert_eq!(
            config::accounts(),
            "http://127.0.0.1:9399/identitytoolkit.googleapis.com"
        );
        let file = std::path::Path::new(&dir).join("history-test.json");
        let client = reqwest::Client::new();
        let pc = Device::new();
        if !file.exists() {
            let email = format!("{}@example.com", uuid::Uuid::new_v4());
            let session = auth::sign_up(&email, "throwaway-1").await.unwrap();
            let name = std::env::var("COMPUTERNAME").unwrap();
            for i in 0..=LIVE_VISITS {
                add_history(&pc.0, &format!("https://pc.test/{i}"), "PC", None).unwrap();
            }
            assert_eq!(waiting_visits(&pc.0), LIVE_VISITS + 1);
            let history = history_json(&pc.0).unwrap();
            mark_history_synced(&pc.0, newest_visit(&history)).unwrap();
            add_history(&pc.0, "https://pc.test/live", "Live", None).unwrap();
            let tabs = merge_tabs(&device_json(&pc.0, &name, None, true, false), "").unwrap();
            for (key, data) in [("history", history), ("tabs", tabs)] {
                assert!(
                    sync::write(&client, &session.id_token, &session.uid, key, &data, None)
                        .await
                        .unwrap()
                        .is_some()
                );
                println!("desktop {key}: {} bytes", data.len());
            }
            std::fs::write(
                file,
                json!({"email":email, "project":config::FIREBASE_PROJECT_ID,
                "id": device_id(&pc.0), "name":name})
                .to_string(),
            )
            .unwrap();
            return;
        }
        let info: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let id = info["id"].as_str().unwrap();
        settings_store::set(&pc.0, DEVICE_KEY, &id).unwrap();
        let session = auth::sign_in(info["email"].as_str().unwrap(), "throwaway-1")
            .await
            .unwrap();
        let read = |key| sync::read(&client, &session.id_token, &session.uid, key);
        let history = read("history").await.unwrap().data.unwrap();
        let tabs = read("tabs").await.unwrap().data.unwrap();
        let others = other_devices(&pc.0, &tabs);
        assert_eq!(others.len(), 1);
        assert_eq!(others[0].name, "Pixel Test");
        let phone = &others[0].id;
        let live = visits_of(&others);
        for first in [true, false] {
            let fresh = Device::new();
            for payload in if first {
                [&history, &live]
            } else {
                [&live, &history]
            } {
                apply_history(&fresh.0, payload).unwrap();
            }
            assert_eq!(device_names(&fresh.0)[phone].name, "Pixel Test");
            assert_eq!(device_names(&fresh.0)[id].name, info["name"]);
            let rows = list_history(&fresh.0, 1000).unwrap();
            assert_eq!(rows.len(), 84);
            for row in rows {
                assert_eq!(
                    row.device,
                    if row.url.starts_with("https://pc.test/") {
                        id
                    } else {
                        phone.as_str()
                    }
                );
            }
            assert_eq!(waiting_visits(&fresh.0), 0);
        }
        apply_history(&pc.0, &history).unwrap();
        remember_devices(&pc.0, &others).unwrap();
        assert!(merge_history(&history_json(&pc.0).unwrap(), &history).is_none());
        assert!(merge_tabs(
            &device_json(&pc.0, info["name"].as_str().unwrap(), None, true, false),
            &tabs
        )
        .is_none());
        println!(
            "Android history {} bytes, tabs {} bytes",
            history.len(),
            tabs.len()
        );
    }

    /// Two devices and what is in the cloud.
    struct Device(Connection);

    impl Device {
        fn new() -> Self {
            let conn = crate::storage::database::in_memory().unwrap();
            crate::storage::migrations::run(&conn).unwrap();
            use_account(&conn, "me").unwrap();
            Self(conn)
        }
        fn upload(&self, cloud: &mut (String, String)) {
            if let Some(all) = merge_bookmarks(&bookmarks_json(&self.0).unwrap(), &cloud.0) {
                cloud.0 = all;
            }
            if let Some(all) = merge_history(&history_json(&self.0).unwrap(), &cloud.1) {
                cloud.1 = all;
            }
        }
        /// What a launch does.
        fn sync(&self, cloud: &mut (String, String)) {
            apply_bookmarks(&self.0, &cloud.0).unwrap();
            apply_history(&self.0, &cloud.1).unwrap();
            self.upload(cloud);
        }
        fn add(&self, url: &str) -> String {
            add_bookmark(&self.0, url, url, None, None).unwrap().id
        }
        fn titles(&self) -> Vec<(String, Option<String>)> {
            let all = list_bookmarks(&self.0).unwrap().into_iter();
            all.map(|b| (b.title, b.folder_id)).collect()
        }
        fn bar(&self) -> Vec<String> {
            let order: Vec<BarOrderRef> = settings_store::get(&self.0, BAR_KEY).unwrap().unwrap();
            order.into_iter().map(|e| e.id).collect()
        }
        fn visit(&self, url: &str, at: i64) {
            self.0
                .execute(
                    "INSERT INTO history(url, title, visited_at, device) VALUES(?1, 't', ?2, ?3)",
                    params![url, at, device_id(&self.0)],
                )
                .unwrap();
        }
        fn visits(&self) -> Vec<String> {
            let all = list_history(&self.0, 100).unwrap().into_iter();
            all.map(|e| e.url).collect()
        }
    }

    fn cloud() -> (String, String) {
        (String::new(), String::new())
    }

    fn entry(id: &str, folder: bool) -> BarOrderRef {
        BarOrderRef {
            id: id.into(),
            folder,
        }
    }

    fn wait() {
        std::thread::sleep(std::time::Duration::from_millis(3));
    }

    #[test]
    fn renames_and_moves_reach_a_device_that_has_the_bookmark() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let (one, two) = (a.add("https://one.test/"), a.add("https://two.test/"));
        a.sync(&mut c);
        b.sync(&mut c);
        // Both change something, and B uploads without having seen A's change.
        rename_bookmark(&a.0, &one, "Renamed").unwrap();
        let folder = add_bookmark_folder(&a.0, "Work", None).unwrap().id;
        set_bookmark_folder(&a.0, &one, Some(&folder)).unwrap();
        save_bar_order(&a.0, &[entry(&two, false), entry(&folder, true)]).unwrap();
        a.upload(&mut c);
        rename_bookmark(&b.0, &two, "Second").unwrap();
        b.upload(&mut c);
        for device in [&a, &b] {
            device.sync(&mut c);
            let mut titles = device.titles();
            titles.sort();
            assert_eq!(
                titles,
                [
                    ("Renamed".into(), Some(folder.clone())),
                    ("Second".into(), None)
                ]
            );
            assert_eq!(device.bar(), [two.clone(), folder.clone()]);
        }
        wait();
        rename_bookmark_folder(&b.0, &folder, "Home").unwrap();
        b.upload(&mut c);
        a.sync(&mut c);
        assert_eq!(list_bookmark_folders(&a.0).unwrap()[0].name, "Home");
    }

    use crate::browser::bookmark_import::Item;

    /// `folder` is a path such as "Food > Recipes".
    fn found(folder: Option<&str>, title: &str, url: &str) -> Item {
        let path = folder.into_iter().flat_map(|path| path.split(" > "));
        Item {
            folder: path.map(String::from).collect(),
            title: title.into(),
            url: url.into(),
        }
    }

    #[test]
    fn imported_bookmarks_reach_the_other_devices_in_the_same_order() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        a.add("https://mine.test/");
        let removed = a.add("https://back.test/");
        a.sync(&mut c);
        b.sync(&mut c);
        remove_bookmark(&a.0, &removed).unwrap();
        let folder = add_bookmark_folder(&a.0, "Work", None).unwrap().id;
        a.sync(&mut c);

        let items = [
            found(None, "", "https://icon.test/"),
            found(Some("Food"), "Pie", "https://pie.test/"),
            found(Some("Work"), "Job", "https://job.test/"),
            found(Some("Food"), "Eat", "https://eat.test/"),
            found(None, "Mine again", "https://mine.test/"),
            found(None, "Back", "https://back.test/"),
            found(None, "Twice", "https://pie.test/"),
        ];
        assert_eq!(
            import_bookmarks(&a.0, &items, usize::MAX).unwrap(),
            Some((5, 0))
        );
        // A second import of the same browser changes nothing, not even the time of the order.
        let before = bookmarks_json(&a.0).unwrap();
        assert_eq!(
            import_bookmarks(&a.0, &items, usize::MAX).unwrap(),
            Some((0, 0))
        );
        assert_eq!(bookmarks_json(&a.0).unwrap(), before);

        a.upload(&mut c);
        b.sync(&mut c);
        for device in [&a, &b] {
            let folders = list_bookmark_folders(&device.0).unwrap();
            let name = |id: &str| folders.iter().find(|f| f.id == id).map(|f| f.name.clone());
            assert_eq!(folders.len(), 2);
            let all = list_bookmarks(&device.0).unwrap();
            let shown: Vec<_> = all
                .iter()
                .map(|b| (b.title.as_str(), b.folder_id.as_deref().and_then(name)))
                .collect();
            let (food, work) = (Some("Food".to_string()), Some("Work".to_string()));
            assert_eq!(
                shown,
                [
                    ("https://mine.test/", None),
                    ("https://icon.test/", None),
                    ("Pie", food.clone()),
                    ("Job", work),
                    ("Eat", food),
                    ("Back", None),
                ]
            );
            assert!(all[1].icon_only);
            let id = |url: &str| all.iter().find(|b| b.url == url).unwrap().id.clone();
            let food = folders
                .iter()
                .find(|f| f.name == "Food")
                .unwrap()
                .id
                .clone();
            assert_eq!(
                device.bar(),
                [
                    folder.clone(),
                    id("https://mine.test/"),
                    id("https://icon.test/"),
                    food,
                    id("https://back.test/"),
                ]
            );
        }
        // Both sides agree, so nothing goes back and forth.
        assert_eq!(merge_bookmarks(&bookmarks_json(&b.0).unwrap(), &c.0), None);
    }

    /// Everything on the bar and inside it, such as "Food(Pie Recipes(Cake)) Mine".
    fn tree(device: &Device) -> String {
        fn show(entries: &[BarOrderRef], folders: &[BookmarkFolder], all: &[Bookmark]) -> String {
            let names = entries.iter().map(|e| {
                if !e.folder {
                    return all.iter().find(|b| b.id == e.id).unwrap().title.clone();
                }
                let name = &folders.iter().find(|f| f.id == e.id).unwrap().name;
                let inside = folder_order(&e.id, folders, all);
                format!("{name}({})", show(&inside, folders, all))
            });
            names.collect::<Vec<_>>().join(" ")
        }
        let folders = list_bookmark_folders(&device.0).unwrap();
        let all = list_bookmarks(&device.0).unwrap();
        let saved = saved_bar_order(&device.0).unwrap();
        show(&bar_order(&saved, &folders, &all), &folders, &all)
    }

    fn folder_named(device: &Device, name: &str) -> BarOrderRef {
        let folders = list_bookmark_folders(&device.0).unwrap();
        entry(&folders.iter().find(|f| f.name == name).unwrap().id, true)
    }

    fn page_named(device: &Device, title: &str) -> BarOrderRef {
        let all = list_bookmarks(&device.0).unwrap();
        entry(&all.iter().find(|b| b.title == title).unwrap().id, false)
    }

    fn nested() -> Vec<Item> {
        vec![
            found(None, "First", "https://first.test/"),
            found(Some("Coll > Movie > Asian"), "Film", "https://film.test/"),
            found(Some("Coll > Movie"), "Cinema", "https://cinema.test/"),
            found(Some("Coll"), "Loose", "https://loose.test/"),
            found(Some("Coll > Tools"), "Hammer", "https://hammer.test/"),
            found(Some("Movie"), "Other", "https://other.test/"),
            found(None, "Last", "https://last.test/"),
        ]
    }
    const NESTED: &str =
        "First Coll(Movie(Asian(Film) Cinema) Loose Tools(Hammer)) Movie(Other) Last";

    #[test]
    fn folders_inside_folders_are_imported_and_synced() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let import = |d: &Device| import_bookmarks(&d.0, &nested(), usize::MAX).unwrap();
        assert_eq!(import(&a), Some((7, 0)));
        assert_eq!(tree(&a), NESTED);
        assert_eq!(import(&a), Some((0, 0)));
        // The other device imports the same browser before they sync.
        import(&b);
        a.sync(&mut c);
        b.sync(&mut c);
        a.sync(&mut c);
        for device in [&a, &b] {
            assert_eq!(tree(device), NESTED);
            assert_eq!(
                merge_bookmarks(&bookmarks_json(&device.0).unwrap(), &c.0),
                None
            );
        }
    }

    #[test]
    fn importing_again_puts_the_flat_folders_of_an_older_ventus_right() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let old: Vec<_> = nested()
            .into_iter()
            .map(|mut item| {
                if !item.folder.is_empty() {
                    item.folder = vec![item.folder.join(" / ")];
                }
                item
            })
            .collect();
        import_bookmarks(&a.0, &old, usize::MAX).unwrap();
        assert!(tree(&a).starts_with("First Coll / Movie / Asian(Film) Coll / Movie(Cinema)"));
        // One that the person made has the same kind of name, and stays.
        add_bookmark_folder(&a.0, "This / That", None).unwrap();
        a.sync(&mut c);
        b.sync(&mut c);
        let again = import_bookmarks(&a.0, &nested(), usize::MAX).unwrap();
        assert_eq!(again, Some((0, 3)));
        a.upload(&mut c);
        b.sync(&mut c);
        for device in [&a, &b] {
            assert_eq!(
                tree(device),
                "First Coll(Loose Movie(Asian(Film) Cinema) Tools(Hammer)) Movie(Other) Last This / That()"
            );
        }
    }

    #[test]
    fn moves_deletes_and_undo_reach_the_other_devices() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        import_bookmarks(&a.0, &nested(), usize::MAX).unwrap();
        a.sync(&mut c);
        b.sync(&mut c);
        let both = |c: &mut (String, String), expected: &str| {
            assert_eq!(tree(&a), expected);
            // B has not seen the change and uploads its own copy first.
            b.upload(c);
            for device in [&a, &b, &a, &b] {
                device.sync(c);
                assert_eq!(tree(device), expected);
            }
            wait();
        };
        let start = bookmark_tree(&a.0).unwrap();
        wait();

        // A folder with folders inside goes onto the bar, ahead of a bookmark.
        let coll = folder_named(&a, "Coll");
        let asian = folder_named(&a, "Asian");
        let last = page_named(&a, "Last");
        let new_ids = move_bookmark_items(&a.0, &[asian.clone()], None, Some(&last.id)).unwrap();
        assert!(new_ids.contains_key(&asian.id));
        both(
            &mut c,
            "First Coll(Movie(Cinema) Loose Tools(Hammer)) Movie(Other) Asian(Film) Last",
        );
        // Several at once into a folder. What lies in a chosen folder goes along with it.
        let items = [
            page_named(&a, "First"),
            coll.clone(),
            folder_named(&a, "Tools"),
            page_named(&a, "Loose"),
        ];
        let asian = folder_named(&a, "Asian");
        let film = page_named(&a, "Film");
        move_bookmark_items(&a.0, &items, Some(&asian.id), Some(&film.id)).unwrap();
        both(
            &mut c,
            "Movie(Other) Asian(First Coll(Movie(Cinema) Loose Tools(Hammer)) Film) Last",
        );
        // In the same folder only the order changes, so the folder keeps its id.
        let coll = folder_named(&a, "Coll");
        let same = move_bookmark_items(&a.0, &[coll.clone()], Some(&asian.id), None).unwrap();
        assert!(same.is_empty());
        both(
            &mut c,
            "Movie(Other) Asian(First Film Coll(Movie(Cinema) Loose Tools(Hammer))) Last",
        );
        // Ahead of itself, into itself, into its own folder, or into one that is gone: nothing.
        let tools = folder_named(&a, "Tools");
        let before = bookmarks_json(&a.0).unwrap();
        for target in [&asian.id, &coll.id, &tools.id, &"gone".to_string()] {
            move_bookmark_items(&a.0, &[asian.clone()], Some(target), None).unwrap();
        }
        assert_eq!(bookmarks_json(&a.0).unwrap(), before);

        let whole = bookmark_tree(&a.0).unwrap();
        remove_bookmark_items(&a.0, &[coll, page_named(&a, "Last")]).unwrap();
        both(&mut c, "Movie(Other) Asian(First Film)");
        restore_bookmarks(&a.0, &whole).unwrap();
        both(
            &mut c,
            "Movie(Other) Asian(First Film Coll(Movie(Cinema) Loose Tools(Hammer))) Last",
        );
        restore_bookmarks(&a.0, &start).unwrap();
        both(&mut c, NESTED);

        // Another address for a bookmark on the bar, which keeps its place.
        let first = page_named(&a, "First").id;
        edit_bookmark(&a.0, &first, None, Some("https://new.test/"), None).unwrap();
        both(&mut c, NESTED);
        let pages = list_bookmarks(&b.0).unwrap();
        assert!(pages.iter().any(|b| b.url == "https://new.test/"));
        assert!(!pages.iter().any(|b| b.url == "https://first.test/"));

        // Name, address and folder in one change, and one undo takes it all back.
        let before = bookmark_tree(&a.0).unwrap();
        let (last, coll) = (page_named(&a, "Last").id, folder_named(&a, "Coll").id);
        let url = Some("https://end.test/");
        edit_bookmark(&a.0, &last, Some("End"), url, Some(&coll)).unwrap();
        both(
            &mut c,
            "First Coll(Movie(Asian(Film) Cinema) Loose Tools(Hammer) End) Movie(Other)",
        );
        restore_bookmarks(&a.0, &before).unwrap();
        both(&mut c, NESTED);

        // A new folder ahead of a bookmark, with a folder from further in and a bookmark in it.
        let items = [folder_named(&a, "Asian"), page_named(&a, "Loose")];
        let last = page_named(&a, "Last").id;
        let new_ids = new_bookmark_folder(&a.0, "New", None, Some(&last), &items).unwrap();
        assert!(new_ids.contains_key(&items[0].id));
        both(
            &mut c,
            "First Coll(Movie(Cinema) Tools(Hammer)) Movie(Other) New(Asian(Film) Loose) Last",
        );
    }

    #[test]
    fn a_folder_whose_parent_is_gone_is_on_the_bar() {
        let a = Device::new();
        let parent = add_bookmark_folder(&a.0, "Work", None).unwrap().id;
        add_bookmark_folder(&a.0, "Home", Some(&parent)).unwrap();
        assert_eq!(tree(&a), "Work(Home())");
        a.0.execute("DELETE FROM bookmark_folders WHERE id = ?1", [&parent])
            .unwrap();
        assert_eq!(tree(&a), "Home()");
    }

    #[test]
    fn thousands_of_bookmarks_fit_into_the_account() {
        let device = Device::new();
        let items: Vec<_> = (0..3000)
            .map(|n| {
                found(
                    Some(&format!("Folder {}", n / 40)),
                    &format!("A page title of the usual length, number {n}"),
                    &format!("https://www.example{n}.com/articles/2026/some-page-title-{n}"),
                )
            })
            .collect();
        let import = |most| import_bookmarks(&device.0, &items, most).unwrap();
        // Too many: nothing is kept, or the bookmarks already here could not sync either.
        let before = bookmarks_json(&device.0).unwrap();
        assert_eq!(import(100_000), None);
        assert_eq!(bookmarks_json(&device.0).unwrap(), before);
        assert_eq!(import(MOST_BOOKMARK_BYTES), Some((3000, 0)));
    }

    #[test]
    fn two_devices_that_import_the_same_browser_share_its_folders() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let items = [
            found(Some("Food"), "Pie", "https://pie.test/"),
            found(Some("Work"), "Job", "https://job.test/"),
        ];
        let import = |device: &Device| import_bookmarks(&device.0, &items, usize::MAX).unwrap();
        import(&a);
        import(&b);
        a.sync(&mut c);
        b.sync(&mut c);
        a.sync(&mut c);
        for device in [&a, &b] {
            // Both agree, so neither saves the whole record again at its next start.
            assert_eq!(
                merge_bookmarks(&bookmarks_json(&device.0).unwrap(), &c.0),
                None
            );
            let folders = list_bookmark_folders(&device.0).unwrap();
            let names: Vec<_> = folders.iter().map(|f| f.name.as_str()).collect();
            assert_eq!(names, ["Food", "Work"]);
            assert_eq!(list_bookmarks(&device.0).unwrap().len(), 2);
        }
        // A folder that was deleted comes back with a new import, and one that got a new name stays.
        let id = |name| {
            let folders = list_bookmark_folders(&a.0).unwrap();
            folders.into_iter().find(|f| f.name == name).unwrap().id
        };
        remove_bookmark_items(&a.0, &[entry(&id("Food"), true)]).unwrap();
        rename_bookmark_folder(&a.0, &id("Work"), "Job hunt").unwrap();
        for url in ["https://pie.test/", "https://job.test/"] {
            remove_bookmark_by_url(&a.0, url).unwrap();
        }
        assert_eq!(import(&a), Some((2, 0)));
        a.upload(&mut c);
        b.sync(&mut c);
        for device in [&a, &b] {
            let folders = list_bookmark_folders(&device.0).unwrap();
            let mut names: Vec<_> = folders.iter().map(|f| f.name.as_str()).collect();
            names.sort();
            assert_eq!(names, ["Food", "Job hunt", "Work"]);
            assert_eq!(list_bookmarks(&device.0).unwrap().len(), 2);
        }
    }

    #[test]
    fn deleted_items_stay_deleted() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let one = a.add("https://one.test/");
        a.add("https://two.test/");
        let folder = add_bookmark_folder(&a.0, "Work", None).unwrap().id;
        set_bookmark_folder(&a.0, &one, Some(&folder)).unwrap();
        a.sync(&mut c);
        b.sync(&mut c);
        wait();
        remove_bookmark_items(&a.0, &[entry(&folder, true)]).unwrap();
        remove_bookmark_by_url(&a.0, "https://two.test/").unwrap();
        a.upload(&mut c);
        assert!(
            !c.0.contains("two.test"),
            "the marker must not name the page"
        );
        // B still has everything, puts another page into the folder, uploads first, and only then
        // looks. That page was not there when the folder was deleted, so it stays, on the bar.
        let three = b.add("https://three.test/");
        set_bookmark_folder(&b.0, &three, Some(&folder)).unwrap();
        b.upload(&mut c);
        for device in [&a, &b, &a] {
            device.sync(&mut c);
            assert_eq!(device.titles(), [("https://three.test/".into(), None)]);
            assert!(list_bookmark_folders(&device.0).unwrap().is_empty());
        }
        // Bookmarked again: that is newer than the marker.
        b.add("https://two.test/");
        b.upload(&mut c);
        a.sync(&mut c);
        assert_eq!(a.titles().len(), 2);
    }

    #[test]
    fn an_older_ventus_cannot_undo_deletes_or_renames() {
        let (a, mut c) = (Device::new(), cloud());
        let one = a.add("https://one.test/");
        a.add("https://two.test/");
        a.upload(&mut c);
        // What the old version keeps of it: no edit times, no markers.
        let mut old: Value = serde_json::from_str(&c.0).unwrap();
        old.as_object_mut().unwrap().remove("deleted");
        old.as_object_mut().unwrap().remove("bar");
        for b in old["bookmarks"].as_array_mut().unwrap() {
            b.as_object_mut().unwrap().remove("edited_at");
        }
        wait();
        rename_bookmark(&a.0, &one, "Renamed").unwrap();
        remove_bookmark_by_url(&a.0, "https://two.test/").unwrap();
        c.0 = old.to_string();
        a.sync(&mut c);
        assert_eq!(a.titles(), [("Renamed".into(), None)]);
    }

    #[test]
    fn a_page_bookmarked_on_both_devices_becomes_one() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let (x, y) = (a.add("https://one.test/"), b.add("https://one.test/"));
        let two = b.add("https://two.test/");
        save_bar_order(&b.0, &[entry(&two, false), entry(&y, false)]).unwrap();
        a.sync(&mut c);
        b.sync(&mut c);
        a.sync(&mut c);
        for device in [&a, &b] {
            assert_eq!(device.titles().len(), 2);
            assert_eq!(device.bar(), [two.clone(), x.clone().min(y.clone())]);
        }
    }

    #[test]
    fn removing_one_of_two_equal_bookmarks_keeps_the_other() {
        let (a, mut c) = (Device::new(), cloud());
        let first = a.add("https://one.test/");
        a.add("https://one.test/");
        a.sync(&mut c);
        remove_bookmark(&a.0, &first).unwrap();
        a.sync(&mut c);
        assert_eq!(a.titles().len(), 1);
    }

    #[test]
    fn deleted_history_stays_deleted_and_later_visits_stay() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let now = chrono::Utc::now().timestamp_millis();
        a.visit("https://old.test/", now - 9000);
        a.visit("https://one.test/", now - 5000);
        a.visit("https://two.test/", now - 4000);
        a.sync(&mut c);
        b.sync(&mut c);
        b.visit("https://b.test/", now - 1000);
        let one = list_history(&a.0, 9).unwrap()[1].id;
        assert_eq!(
            delete_matching_history(&a.0, &only(one)).unwrap(),
            [(one, "https://one.test/".to_string())]
        );
        a.upload(&mut c);
        assert!(!c.1.contains("one.test"));
        // B uploads its old copy first.
        b.upload(&mut c);
        for device in [&a, &b] {
            device.sync(&mut c);
            assert_eq!(
                device.visits(),
                ["https://b.test/", "https://two.test/", "https://old.test/"]
            );
        }
        // "Today" runs until midnight. A page opened after deleting it is kept.
        delete_history_range(&a.0, now - 4500, now + 80_000_000, 0).unwrap();
        note_history_deleted(&a.0, now - 4500, now + 80_000_000).unwrap();
        a.upload(&mut c);
        wait();
        b.visit("https://later.test/", chrono::Utc::now().timestamp_millis());
        b.sync(&mut c);
        assert_eq!(b.visits(), ["https://later.test/", "https://old.test/"]);
        clear_history(&b.0).unwrap();
        wait();
        a.visit("https://new.test/", chrono::Utc::now().timestamp_millis());
        b.upload(&mut c);
        a.sync(&mut c);
        assert_eq!(a.visits(), ["https://new.test/"]);
    }

    #[test]
    fn an_older_ventus_skips_the_history_markers() {
        let a = Device::new();
        a.visit("https://one.test/", 5);
        clear_history(&a.0).unwrap();
        let entries: Vec<HistoryEntry> =
            serde_json::from_str(&history_json(&a.0).unwrap()).unwrap();
        assert!(entries.len() == 1 && !is_valid_url(&entries[0].url));
    }

    #[test]
    fn deletions_do_not_follow_into_another_account() {
        let a = Device::new();
        a.add("https://one.test/");
        a.visit("https://one.test/", 5);
        remove_bookmark_by_url(&a.0, "https://one.test/").unwrap();
        clear_history(&a.0).unwrap();
        use_account(&a.0, "me").unwrap();
        assert_eq!(Bookmarks::load(&a.0).unwrap().deleted.len(), 1);
        let theirs = r#"[{"id":0,"title":"","url":"https://two.test/","visited_at":9999999999999,"device":"p1","device_name":"My phone","platform":"android"}]"#;
        apply_history(&a.0, theirs).unwrap();
        use_account(&a.0, "me").unwrap();
        assert!(history_json(&a.0).unwrap().contains("My phone"));
        use_account(&a.0, "someone else").unwrap();
        assert!(!history_json(&a.0).unwrap().contains("My phone"));
        assert!(Bookmarks::load(&a.0).unwrap().deleted.is_empty());
        assert!(history_deletions(&a.0).unwrap().is_empty());
    }

    #[test]
    fn history_does_not_follow_into_another_account() {
        let device = Device(crate::storage::database::in_memory().unwrap());
        crate::storage::migrations::run(&device.0).unwrap();
        let conn = &device.0;
        let now = chrono::Utc::now().timestamp_millis();
        device.visit("https://before.test/", now - 9);
        use_account(conn, "first").unwrap();
        assert!(is_account(conn, "first") && !is_replaced(conn, "first"));
        assert_eq!(waiting_visits(conn), 1);
        assert!(history_json(conn).unwrap().contains("before.test"));

        // Enough to fill the record, all newer than what the second account has.
        for n in 0..HISTORY_LIMIT {
            device.visit("https://first.test/", now - 1000 - n);
        }
        // From a device whose clock runs ahead.
        device.visit("https://first.test/ahead", now + 3_600_000);
        use_account(conn, "second").unwrap();
        assert!(is_replaced(conn, "first") && !is_account(conn, "first"));
        let mine =
            r#"[{"id":0,"title":"","url":"https://second.test/","visited_at":5,"device":"p"}]"#;
        apply_history(conn, mine).unwrap();
        apply_history(conn, mine).unwrap();
        let all = list_history(conn, 5000).unwrap();
        assert_eq!(all.len(), HISTORY_LIMIT as usize + 3);
        assert_eq!(waiting_visits(conn), 0);
        assert!(!device_json(conn, "PC", None, true, true).contains("first.test"));
        assert!(merge_history(&history_json(conn).unwrap(), mine).is_none());

        // Also when the clock was set back.
        device.visit("https://new.test/", now - 5000);
        let sent = merge_history(&history_json(conn).unwrap(), mine).unwrap();
        let sent = History::parse(&sent).entries;
        let sent: Vec<_> = sent.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(sent, ["https://new.test/", "https://second.test/"]);
        assert_eq!(waiting_visits(conn), 1);

        // "Clear all" of the second account takes its own visits only.
        let cleared = format!(r#"[{{"id":0,"url":"","title":"","visited_at":0,"until":{now}}}]"#);
        apply_history(conn, &cleared).unwrap();
        assert_eq!(list_history(conn, 5000).unwrap().len(), all.len() - 1);
        assert!(!history_json(conn).unwrap().contains(".test"));

        // Back in the first account, which still has its own.
        use_account(conn, "first").unwrap();
        let cloud = format!(
            r#"[{{"id":0,"title":"","url":"https://before.test/","visited_at":{}}}]"#,
            now - 9
        );
        apply_history(conn, &cloud).unwrap();
        assert!(merge_history(&history_json(conn).unwrap(), &cloud).is_none());
        assert_eq!(list_history(conn, 5000).unwrap().len(), all.len() - 1);
        // The person's own "clear all" takes everything.
        clear_history(conn).unwrap();
        assert!(list_history(conn, 5000).unwrap().is_empty());
    }

    #[test]
    fn unsafe_addresses_from_the_cloud_are_left_out() {
        let a = Device::new();
        let bad = json!({"bookmarks": [
            {"id":"1","url":"javascript:alert(1)","title":"x","position":0,"created_at":1},
            {"id":"2","url":"https://ok.test/","title":"ok","favicon":"file:///c:/x","position":0,"created_at":1},
            {"id":"3"}]});
        apply_bookmarks(&a.0, &bad.to_string()).unwrap();
        let all = list_bookmarks(&a.0).unwrap();
        assert!(all.len() == 1 && all[0].favicon.is_none());
        apply_bookmarks(&a.0, "not json").unwrap();
        assert_eq!(a.titles().len(), 1);
    }

    #[test]
    fn a_bookmark_saved_without_https_syncs_too() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        a.add("example.com");
        a.sync(&mut c);
        b.sync(&mut c);
        assert_eq!(list_bookmarks(&b.0).unwrap()[0].url, "https://example.com");
        crate::storage::migrations::run(&a.0).unwrap();
        assert_eq!(list_bookmarks(&a.0).unwrap()[0].url, "https://example.com");
    }

    #[test]
    fn the_order_inside_a_folder_follows_and_then_nothing_is_left_to_upload() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let one = a.add("https://one.test/");
        a.add("https://two.test/");
        a.sync(&mut c);
        b.sync(&mut c);
        let order = |d: &Device| -> Vec<String> {
            list_bookmarks(&d.0)
                .unwrap()
                .into_iter()
                .map(|b| b.url)
                .collect()
        };
        assert_eq!(order(&b), ["https://two.test/", "https://one.test/"]);
        let first = list_bookmarks(&a.0).unwrap()[0].id.clone();
        move_bookmark_items(&a.0, &[entry(&one, false)], None, Some(&first)).unwrap();
        a.upload(&mut c);
        b.sync(&mut c);
        assert_eq!(order(&b), ["https://one.test/", "https://two.test/"]);
        for device in [&a, &b] {
            assert!(merge_bookmarks(&bookmarks_json(&device.0).unwrap(), &c.0).is_none());
            assert!(merge_history(&history_json(&device.0).unwrap(), &c.1).is_none());
        }
    }

    fn open(url: &str, title: &str) -> super::SavedTab {
        super::SavedTab {
            url: url.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn unchanged_startup_is_free_but_deletions_and_renames_propagate() {
        let a = Device::new();
        let now = chrono::Utc::now().timestamp_millis();
        a.visit("https://example.test/", now);
        let startup = |name| device_json(&a.0, name, None, true, true);
        let cloud = merge_tabs(&startup("PC"), "").unwrap();
        let mut previous: Value = serde_json::from_str(&cloud).unwrap();
        let id = device_id(&a.0);
        previous["devices"][&id]["updated_at"] = json!(now - 60_000);
        assert!(merge_tabs(&startup("PC"), &previous.to_string()).is_none());
        previous["devices"][&id]["updated_at"] = json!(now - RESTATE_MS);
        assert!(merge_tabs(&startup("PC"), &previous.to_string()).is_some());
        let renamed = merge_tabs(&startup("Laptop"), &cloud).unwrap();
        let b = Device::new();
        let devices = other_devices(&b.0, &renamed);
        assert_eq!(devices[0].name, "Laptop");
        assert_eq!(devices[0].visits.len(), 1);
        a.0.execute("DELETE FROM history", []).unwrap();
        let cleared = merge_tabs(&startup("Laptop"), &renamed).unwrap();
        assert!(other_devices(&b.0, &cleared)[0].visits.is_empty());
        assert!(merge_tabs(&startup("Laptop"), &cleared).is_none());
    }

    #[test]
    fn tabs_and_new_visits_travel_together() {
        let (a, b) = (Device::new(), Device::new());
        let now = chrono::Utc::now().timestamp_millis();
        a.visit("https://one.test/", now);
        let mine = |title: &str| {
            device_json(
                &a.0,
                "PC",
                Some(vec![
                    open("https://one.test/", title),
                    open("neura://newtab", "x"),
                ]),
                true,
                false,
            )
        };
        let cloud = merge_tabs(&mine("One"), "").unwrap();
        assert!(
            merge_tabs(&mine("(1) One"), &cloud).is_none(),
            "a blinking title is no upload"
        );

        let seen = other_devices(&b.0, &cloud);
        assert_eq!(
            (seen.len(), seen[0].name.as_str(), seen[0].tabs.len()),
            (1, "PC", 1)
        );
        apply_history(&b.0, &visits_of(&seen)).unwrap();
        assert_eq!(b.visits(), ["https://one.test/"]);
        assert_eq!(
            waiting_visits(&b.0),
            0,
            "a visit from elsewhere is not sent back"
        );
        assert!(other_devices(&a.0, &cloud).is_empty());

        a.visit("https://two.test/", now + 1);
        let cloud = merge_tabs(&mine("One"), &cloud).unwrap();
        mark_history_synced(&a.0, newest_visit(&history_json(&a.0).unwrap())).unwrap();
        assert_eq!(waiting_visits(&a.0), 0);
        assert!(merge_tabs(&mine("One"), &cloud).is_none());

        let both = merge_tabs(
            &device_json(&b.0, "Laptop", Some(vec![]), true, false),
            &cloud,
        )
        .unwrap();
        assert_eq!(other_devices(&a.0, &both).len(), 1);
        let gone = merge_tabs(&device_json(&a.0, "PC", None, false, false), &both).unwrap();
        assert!(other_devices(&b.0, &gone).is_empty());
        assert!(merge_tabs(&device_json(&a.0, "PC", None, false, false), &gone).is_none());
    }

    fn only(id: i64) -> HistoryQuery {
        HistoryQuery {
            ids: Some(vec![id]),
            ..Default::default()
        }
    }

    #[test]
    fn a_deletion_in_a_long_history_neither_repeats_nor_returns_visits() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        for n in 0..HISTORY_LIMIT + 500 {
            for device in [&a, &b] {
                device.visit(&format!("https://a.test/{n}"), 1000 + n);
            }
        }
        a.sync(&mut c);
        b.sync(&mut c);
        for at in [5, 700, 1300] {
            let id = list_history(&b.0, 9999).unwrap()[at].id;
            delete_matching_history(&b.0, &only(id)).unwrap();
        }
        for _ in 0..2 {
            b.sync(&mut c);
            a.sync(&mut c);
        }
        for device in [&a, &b] {
            let all = list_history(&device.0, 9999).unwrap();
            let once: HashSet<i64> = all.iter().map(|e| e.visited_at).collect();
            assert_eq!(all.len() as i64, HISTORY_LIMIT + 497);
            assert_eq!(once.len(), all.len());
        }
    }

    fn devices(d: &Device) -> Vec<(String, String)> {
        let all = list_history(&d.0, 100).unwrap().into_iter();
        all.map(|e| (e.title, e.device)).collect()
    }

    #[test]
    fn a_visit_keeps_its_device_everywhere() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        let (a_id, b_id) = (device_id(&a.0), device_id(&b.0));
        add_history(&a.0, "https://a.test/", "A", None).unwrap();
        a.sync(&mut c);
        wait();
        add_history(&b.0, "https://b.test/", "B", None).unwrap();
        b.sync(&mut c);
        a.sync(&mut c);
        let both = [("B", &b_id), ("A", &a_id)].map(|(t, d)| (t.to_string(), d.clone()));
        assert_eq!(devices(&a), both);
        assert_eq!(devices(&b), both);

        // An older Ventus saves the history without the devices. Nothing is lost here, and a new
        // device learns them from the next upload or from the visits that come with the tabs.
        let mut stripped: Value = serde_json::from_str(&c.1).unwrap();
        for line in stripped.as_array_mut().unwrap() {
            line.as_object_mut().unwrap().remove("device");
        }
        c.1 = stripped.to_string();
        assert!(
            merge_history(&history_json(&a.0).unwrap(), &c.1).is_none(),
            "not worth an upload, or old and new versions would answer each other"
        );
        a.sync(&mut c);
        assert_eq!(devices(&a), both);
        let new = Device::new();
        apply_history(&new.0, &c.1).unwrap();
        assert!(devices(&new).iter().all(|(_, device)| device.is_empty()));
        let tabs = merge_tabs(&device_json(&a.0, "PC", None, true, false), "").unwrap();
        let seen = other_devices(&new.0, &tabs);
        apply_history(&new.0, &visits_of(&seen)).unwrap();
        assert_eq!(devices(&new)[1], both[1]);

        // The name stays known after the device left the account.
        remember_devices(&new.0, &seen).unwrap();
        remember_devices(&new.0, &[]).unwrap();
        assert_eq!(device_names(&new.0)[&a_id].name, "PC");
    }

    /// Ventus 1.0.49 knew the device of new visits only.
    #[test]
    fn old_visits_get_their_device_once() {
        let conn = crate::storage::database::in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
            CREATE TABLE history (id INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '', workspace_id TEXT, visited_at INTEGER NOT NULL,
                synced INTEGER NOT NULL DEFAULT 1, device TEXT NOT NULL DEFAULT '');
            INSERT INTO settings VALUES('sync_device', '"me"'), ('device_names',
                '{"ph":{"name":"Phone","platform":"android"},"ph0":{"name":"Phone","platform":"android"}}');
            INSERT INTO history(url, visited_at, device) VALUES
                ('https://a.test/', 100, ''), ('https://a.test/', 200, ''), ('https://a.test/', 300, ''),
                ('https://a.test/', 350, ''), ('https://a.test/', 250, ''), ('https://a.test/', 150, ''),
                ('https://a.test/', 400, ''), ('https://a.test/', 500, ''),
                ('https://a.test/', 600, 'me'), ('https://a.test/', 700, 'ph');"#,
        )
        .unwrap();
        let count = |device: &str| {
            let query = repositories::HistoryQuery {
                view: repositories::HistoryView {
                    device: Some(device.into()),
                    ..Default::default()
                },
                ..Default::default()
            };
            repositories::count_history(&conn, &query).unwrap().1
        };
        for _ in 0..2 {
            crate::storage::migrations::run(&conn).unwrap();
            // Neither order nor identical names establish identity.
            assert_eq!(
                [count("me"), count("ph"), count("ph0"), count("")],
                [1, 1, 0, 8]
            );
        }
        // An unknown device stays unknown in the account, so another device can still tell.
        let json: Value = serde_json::from_str(&history_json(&conn).unwrap()).unwrap();
        let named = |at: i64| {
            let line = json
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["visited_at"] == at);
            line.unwrap()["device"].as_str().map(str::to_string)
        };
        assert_eq!((named(100), named(250)), (None, None));

        let line = |at: i64, device: &str| json!({"id": 0, "url": "https://a.test/", "title": "", "visited_at": at, "device": device});
        // The phone names what it knows, and an older Ventus sends a visit without a name.
        let cloud = json!([
            line(400, "ph0"),
            line(250, "tablet"),
            line(800, ""),
            line(100, "")
        ]);
        apply_history(&conn, &cloud.to_string()).unwrap();
        assert_eq!(count("tablet"), 1, "the real device fills the gap");
        assert_eq!([count("me"), count("ph"), count("")], [1, 1, 7]);
        assert_eq!(count("ph0"), 1);
    }

    #[test]
    fn requeued_imports_never_travel_as_this_computers_visits() {
        let a = Device::new();
        for id in ["phone", ""] {
            a.0.execute("INSERT INTO history(url,title,visited_at,device,synced) VALUES('https://a.test/', 'A', 123, ?1, 0)",[id]).unwrap();
        }
        let packet: Value =
            serde_json::from_str(&device_json(&a.0, "PC", None, true, false)).unwrap();
        assert_eq!(packet["entry"]["visits"], json!([]));
    }

    #[test]
    fn names_survive_tab_expiry_without_a_second_upload() {
        let a = Device::new();
        let phone = r#"[{"id":0,"url":"https://a.test/","title":"A","visited_at":123,"device":"abc","device_name":"Pixel","platform":"android"}]"#;
        apply_history(&a.0, phone).unwrap();
        assert_eq!(device_names(&a.0)["abc"].name, "Pixel");
        let json = history_json(&a.0).unwrap();
        assert!(json.contains("Pixel"));
        assert!(merge_history(&json, phone).is_none());
    }

    #[test]
    fn a_new_install_does_not_claim_the_history_of_the_account() {
        let new = Device::new();
        let lines =
            Value::from_iter([300, 200, 100].map(
                |at| json!({"id": 0, "url": "https://a.test/", "title": "", "visited_at": at}),
            ));
        apply_history(&new.0, &lines.to_string()).unwrap();
        crate::storage::migrations::run(&new.0).unwrap();
        assert!(devices(&new).iter().all(|(_, device)| device.is_empty()));
    }

    #[test]
    fn the_account_gets_short_lines_that_older_versions_read() {
        /// What Ventus 1.0.48 reads.
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Old {
            id: i64,
            url: String,
            title: String,
            workspace_id: Option<String>,
            visited_at: i64,
        }
        let a = Device::new();
        let long = "\u{e9}".repeat(500);
        add_history(&a.0, "https://a.test/", &long, Some("work")).unwrap();
        let json = history_json(&a.0).unwrap();
        assert!(!json.contains("workspace_id") && !json.contains("favicon"));
        let old: Vec<Old> = serde_json::from_str(&json).unwrap();
        assert_eq!(old[0].url, "https://a.test/");
        assert_eq!(old[0].title.chars().count(), LONGEST_TITLE);

        // The long form that is in the account already is no reason to save again.
        let mut before: Value = serde_json::from_str(&json).unwrap();
        before[0]["id"] = 7.into();
        before[0]["title"] = long.into();
        before[0]["workspace_id"] = "work".into();
        before[0]["favicon"] = Value::Null;
        assert!(merge_history(&json, &before.to_string()).is_none());
    }

    #[test]
    fn sync_does_not_shorten_the_history_of_this_computer() {
        let (a, b, mut c) = (Device::new(), Device::new(), cloud());
        for n in 0..HISTORY_LIMIT + 200 {
            a.visit(&format!("https://a.test/{n}"), 1000 + n);
        }
        b.visit("https://b.test/", 5000);
        b.upload(&mut c);
        for _ in 0..2 {
            a.sync(&mut c);
            let all = list_history(&a.0, 9999).unwrap();
            assert_eq!(all.len() as i64, HISTORY_LIMIT + 201);
        }
    }

    #[test]
    fn tabs_from_the_cloud_are_web_pages_only() {
        let a = Device::new();
        let bad = json!({"devices": {"x": {"name": "Phone", "tabs": [
            {"url": "javascript:alert(1)"}, {"url": "https://ok.test/", "favicon": "file:///c:/x"}]}, "y": 5}});
        let seen = other_devices(&a.0, &bad.to_string());
        assert!(seen.len() == 1 && seen[0].tabs == [open("https://ok.test/", "")]);
        assert!(other_devices(&a.0, "not json").is_empty());
    }

    #[test]
    fn settings_go_up_only_when_they_are_newer() {
        assert!(merge_settings(r#"{"settings_rev":5}"#, "").is_some());
        assert!(merge_settings(r#"{"settings_rev":5}"#, r#"{"settings_rev":5}"#).is_none());
        assert!(merge_settings(r#"{"settings_rev":5}"#, r#"{"settings_rev":6}"#).is_none());
    }

    #[test]
    fn deleted_spans_are_joined_and_limited() {
        assert_eq!(
            join_spans(vec![(5, 9), (1, 3), (3, 4), (6, 7), (8, 8)]),
            [(1, 4), (5, 9)]
        );
        let mut many: Vec<Span> = (0..4100).map(|n| (1000 + n * 2, 1001 + n * 2)).collect();
        many.push((0, 900));
        let kept = join_spans(many);
        assert_eq!(kept.len(), MAX_HISTORY_DELETIONS);
        assert_eq!(kept[0], (0, 900));
    }
}
