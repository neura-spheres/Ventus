use super::cloud_merge::{
    bar_order, bookmark_key, bookmarks_json, device_id, note_history_deleted, note_order_changed,
    same_device, save_bar_order, saved_bar_order,
};
use crate::browser::{
    bookmark_import,
    downloads::{Download, DownloadStatus},
    search_engine::SearchEngine,
    tab::Tab,
    workspace::Workspace,
};
use crate::ui::events::BarOrderRef;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTab {
    pub id: String,
    pub workspace_id: String,
    pub url: String,
    pub title: String,
    pub favicon: Option<String>,
    pub pinned: bool,
    pub is_essential: bool,
    pub created_at: i64,
    pub last_active_at: i64,
    pub back_stack: Vec<String>,
    pub forward_stack: Vec<String>,
    pub position: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    pub version: u32,
    pub saved_at: i64,
    pub active_workspace_id: String,
    pub active_tab_id: Option<String>,
    pub workspaces: Vec<Workspace>,
    pub tabs: Vec<SavedTab>,
}

pub fn save_session(
    conn: &Connection,
    workspaces: &[Workspace],
    active_workspace_id: &str,
    tabs: &[Tab],
    active_id: Option<&str>,
) -> Result<()> {
    let state = build_session(workspaces, active_workspace_id, tabs, active_id);
    let json = serde_json::to_string(&state)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM tabs", [])?;
    tx.execute("DELETE FROM workspaces", [])?;
    let mut ws_stmt = tx.prepare_cached(
        "INSERT INTO workspaces(id, name, icon, accent_color, position, created_at, is_incognito) VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?;
    for ws in &state.workspaces {
        ws_stmt.execute(params![
            ws.id,
            ws.name,
            ws.icon,
            ws.accent_color,
            ws.position,
            ws.created_at,
            ws.is_incognito as i32
        ])?;
    }
    drop(ws_stmt);
    let mut tab_stmt = tx.prepare_cached(
        "INSERT INTO tabs(id, workspace_id, url, title, pinned, is_essential, position, created_at, last_active_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    for tab in &state.tabs {
        tab_stmt.execute(params![
            tab.id,
            tab.workspace_id,
            tab.url,
            tab.title,
            tab.pinned as i32,
            tab.is_essential as i32,
            tab.position as i64,
            tab.created_at,
            tab.last_active_at,
        ])?;
    }
    drop(tab_stmt);
    tx.execute(
        "INSERT INTO settings(key, value) VALUES('session_state', ?1) ON CONFLICT(key) DO UPDATE SET value=?1",
        [json],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn load_session(conn: &Connection) -> Result<Option<SessionState>> {
    let saved = conn.query_row(
        "SELECT value FROM settings WHERE key = 'session_state'",
        [],
        |row| row.get::<_, String>(0),
    );
    if let Ok(json) = saved {
        if let Ok(state) = serde_json::from_str::<SessionState>(&json) {
            return Ok(normalize_session(state));
        }
    }

    let mut stmt =
        conn.prepare("SELECT id, workspace_id, url, title, pinned, is_essential, position, created_at, last_active_at FROM tabs ORDER BY position ASC")?;
    let rows = stmt.query_map([], |row| {
        Ok(SavedTab {
            id: row.get(0)?,
            workspace_id: row.get(1)?,
            url: row.get(2)?,
            title: row.get(3)?,
            favicon: None,
            pinned: row.get::<_, i32>(4)? != 0,
            is_essential: row.get::<_, i32>(5)? != 0,
            position: row.get(6)?,
            created_at: row.get(7)?,
            last_active_at: row.get(8)?,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
        })
    })?;
    let tabs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if tabs.is_empty() {
        return Ok(None);
    }
    let workspaces = list_workspaces(conn).unwrap_or_default();
    let state = SessionState {
        version: 1,
        saved_at: chrono::Utc::now().timestamp_millis(),
        active_workspace_id: String::new(),
        active_tab_id: None,
        workspaces,
        tabs,
    };
    Ok(normalize_session(state))
}

fn build_session(
    workspaces: &[Workspace],
    active_workspace_id: &str,
    tabs: &[Tab],
    active_id: Option<&str>,
) -> SessionState {
    let mut safe_workspaces: Vec<Workspace> = workspaces
        .iter()
        .filter(|ws| safe_id(&ws.id) && !ws.name.trim().is_empty() && !ws.is_incognito)
        .cloned()
        .collect();
    if safe_workspaces.is_empty() {
        safe_workspaces.push(Workspace::default());
    }
    let private_ids: std::collections::HashSet<String> = workspaces
        .iter()
        .filter(|ws| ws.is_incognito)
        .map(|ws| ws.id.clone())
        .collect();
    let workspace_ids: std::collections::HashSet<String> =
        safe_workspaces.iter().map(|ws| ws.id.clone()).collect();
    let fallback_ws = safe_workspaces[0].id.clone();
    let mut safe_tabs = Vec::new();
    for (pos, tab) in tabs.iter().enumerate() {
        if !safe_id(&tab.id) || !safe_tab_url(&tab.url) {
            continue;
        }
        if private_ids.contains(&tab.workspace_id) {
            continue;
        }
        let workspace_id = if workspace_ids.contains(&tab.workspace_id) {
            tab.workspace_id.clone()
        } else {
            fallback_ws.clone()
        };
        safe_tabs.push(SavedTab {
            id: tab.id.clone(),
            workspace_id,
            url: tab.url.clone(),
            title: clean_text(&tab.title, 512),
            favicon: tab.favicon.as_ref().filter(|v| safe_url(v)).cloned(),
            pinned: tab.pinned,
            is_essential: tab.is_essential,
            created_at: tab.created_at,
            last_active_at: if active_id == Some(tab.id.as_str()) {
                i64::MAX
            } else {
                tab.last_active_at
            },
            back_stack: clean_stack(&tab.back_stack),
            forward_stack: clean_stack(&tab.forward_stack),
            position: pos as i32,
        });
    }
    if safe_tabs.is_empty() {
        let mut tab = Tab::new(fallback_ws.clone(), Tab::new_tab_url());
        if let Some(id) = active_id.filter(|id| safe_id(id)) {
            tab.id = id.to_string();
        }
        safe_tabs.push(SavedTab {
            id: tab.id,
            workspace_id: fallback_ws.clone(),
            url: Tab::new_tab_url().to_string(),
            title: "New Tab".to_string(),
            favicon: None,
            pinned: false,
            is_essential: false,
            created_at: tab.created_at,
            last_active_at: i64::MAX,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            position: 0,
        });
    }
    let active_tab_id = active_id
        .filter(|id| safe_tabs.iter().any(|tab| tab.id == *id))
        .map(|id| id.to_string())
        .or_else(|| {
            safe_tabs
                .iter()
                .max_by_key(|tab| tab.last_active_at)
                .map(|tab| tab.id.clone())
        });
    let active_workspace_id = if let Some(ws_id) = active_tab_id
        .as_ref()
        .and_then(|id| safe_tabs.iter().find(|tab| &tab.id == id))
        .map(|tab| tab.workspace_id.clone())
    {
        ws_id
    } else if safe_workspaces
        .iter()
        .any(|ws| ws.id == active_workspace_id)
    {
        active_workspace_id.to_string()
    } else {
        fallback_ws
    };
    SessionState {
        version: 1,
        saved_at: chrono::Utc::now().timestamp_millis(),
        active_workspace_id,
        active_tab_id,
        workspaces: safe_workspaces,
        tabs: safe_tabs,
    }
}

fn normalize_session(mut state: SessionState) -> Option<SessionState> {
    let private_ids: std::collections::HashSet<String> = state
        .workspaces
        .iter()
        .filter(|ws| ws.is_incognito)
        .map(|ws| ws.id.clone())
        .collect();
    state
        .workspaces
        .retain(|ws| safe_id(&ws.id) && !ws.name.trim().is_empty() && !ws.is_incognito);
    if state.workspaces.is_empty() {
        state.workspaces.push(Workspace::default());
    }
    let workspace_ids: std::collections::HashSet<String> =
        state.workspaces.iter().map(|ws| ws.id.clone()).collect();
    let fallback_ws = state.workspaces[0].id.clone();
    state.tabs.retain(|tab| {
        safe_id(&tab.id) && safe_tab_url(&tab.url) && !private_ids.contains(&tab.workspace_id)
    });
    for (pos, tab) in state.tabs.iter_mut().enumerate() {
        if !workspace_ids.contains(&tab.workspace_id) {
            tab.workspace_id = fallback_ws.clone();
        }
        tab.title = clean_text(&tab.title, 512);
        tab.favicon = tab.favicon.as_ref().filter(|v| safe_url(v)).cloned();
        tab.back_stack = clean_stack(&tab.back_stack);
        tab.forward_stack = clean_stack(&tab.forward_stack);
        tab.position = pos as i32;
    }
    if state.tabs.is_empty() {
        return None;
    }
    if !state
        .workspaces
        .iter()
        .any(|ws| ws.id == state.active_workspace_id)
    {
        state.active_workspace_id = state
            .active_tab_id
            .as_ref()
            .and_then(|id| state.tabs.iter().find(|tab| &tab.id == id))
            .map(|tab| tab.workspace_id.clone())
            .unwrap_or(fallback_ws);
    }
    if !state
        .active_tab_id
        .as_ref()
        .map(|id| state.tabs.iter().any(|tab| &tab.id == id))
        .unwrap_or(false)
    {
        state.active_tab_id = state
            .tabs
            .iter()
            .max_by_key(|tab| tab.last_active_at)
            .map(|tab| tab.id.clone());
    }
    if let Some(ws_id) = state
        .active_tab_id
        .as_ref()
        .and_then(|id| state.tabs.iter().find(|tab| &tab.id == id))
        .map(|tab| tab.workspace_id.clone())
    {
        state.active_workspace_id = ws_id;
    }
    Some(state)
}

fn clean_stack(urls: &[String]) -> Vec<String> {
    urls.iter()
        .filter(|url| safe_url(url))
        .take(100)
        .cloned()
        .collect()
}

fn clean_text(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\t' || *c == '\n')
        .take(max)
        .collect()
}

fn safe_id(id: &str) -> bool {
    !id.trim().is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Open tabs may also be local files (a PDF opened from Explorer), as in Chromium's session.
fn safe_tab_url(url: &str) -> bool {
    if crate::utils::url::is_chatgpt_sign_in_url(url) {
        return false;
    }
    safe_url(url) || (url.len() <= 4096 && url.trim().starts_with("file:///"))
}

fn safe_url(url: &str) -> bool {
    if url.len() > 4096 {
        return false;
    }
    let trimmed = url.trim();
    if trimmed == Tab::new_tab_url() {
        return true;
    }
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

pub fn list_workspaces(conn: &Connection) -> Result<Vec<Workspace>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, icon, accent_color, position, created_at, is_incognito FROM workspaces ORDER BY position ASC"
    )?;
    let rows = stmt.query_map([], |row| {
        let is_incognito_i: i32 = row.get(6).unwrap_or(0);
        Ok(Workspace {
            id: row.get(0)?,
            name: row.get(1)?,
            icon: row.get(2)?,
            accent_color: row.get(3)?,
            created_at: row.get(5)?,
            position: row.get(4)?,
            is_incognito: is_incognito_i != 0,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn save_workspace(conn: &Connection, ws: &Workspace) -> Result<()> {
    conn.execute(
        "INSERT INTO workspaces(id, name, icon, accent_color, position, created_at, is_incognito) VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(id) DO UPDATE SET name=?2, icon=?3, accent_color=?4, position=?5, is_incognito=?7",
        params![ws.id, ws.name, ws.icon, ws.accent_color, ws.position, ws.created_at, ws.is_incognito as i32],
    )?;
    Ok(())
}

pub fn delete_workspace(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM workspaces WHERE id = ?1", [id])?;
    Ok(())
}

/// All bookmarks share one record of at most 1 MiB in the account, so what is not set is left out.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Bookmark {
    pub id: String,
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    pub position: i32,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub icon_only: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub edited_at: i64,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn edit_time() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn note_bookmark_deleted(conn: &Connection, key: &str, last_change: i64) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO bookmark_deletions(key, deleted_at) VALUES(?1,?2)",
        params![key, edit_time().max(last_change)],
    )?;
    Ok(())
}

/// The edit time for a new bookmark or folder: newer than its own deletion, even if that came from
/// a device whose clock runs ahead.
fn after_deletion(conn: &Connection, key: &str) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "SELECT COALESCE(MAX(deleted_at) + 1, 0) FROM bookmark_deletions WHERE key = ?1",
        )?
        .query_row([key], |row| row.get(0))?)
}

pub fn add_bookmark(
    conn: &Connection,
    url: &str,
    title: &str,
    favicon: Option<&str>,
    folder_id: Option<&str>,
) -> Result<Bookmark> {
    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp_millis();
    let favicon = favicon.filter(|url| safe_url(url));
    // New bookmarks go to the top of the list (smallest position).
    let position: i32 = conn
        .query_row(
            "SELECT COALESCE(MIN(position), 0) - 1 FROM bookmarks",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let edited_at = after_deletion(conn, &bookmark_key(url))?;
    conn.execute(
        "INSERT INTO bookmarks(id, url, title, favicon, folder_id, position, created_at, edited_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, url, title, favicon, folder_id, position, now, edited_at],
    )?;
    Ok(Bookmark {
        id,
        url: url.to_string(),
        title: title.to_string(),
        favicon: favicon.map(String::from),
        folder_id: folder_id.map(String::from),
        position,
        created_at: now,
        icon_only: false,
        edited_at,
    })
}

/// Adds bookmarks read from another browser after the ones already here. A page that is already
/// bookmarked stays as it is, and a folder with the same name takes in the new ones, so importing
/// twice adds nothing. Returns how many were added, or None if the result would be more than
/// `most_bytes` in the account. Then nothing is saved, as it would stop all bookmarks from syncing.
pub fn import_bookmarks(
    conn: &Connection,
    items: &[bookmark_import::Item],
    most_bytes: usize,
) -> Result<Option<usize>> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let bookmarks = list_bookmarks(&tx)?;
    let folders = list_bookmark_folders(&tx)?;
    let mut order = bar_order(&saved_bar_order(&tx)?, &folders, &bookmarks);
    let mut place = bookmarks.iter().map(|b| b.position).max().unwrap_or(-1);
    let mut folder_place = folders.iter().map(|f| f.position).max().unwrap_or(-1);
    let mut known: HashSet<String> = bookmarks
        .into_iter()
        .map(|b| bookmark_import::page_url(&b.url).unwrap_or(b.url))
        .collect();
    let mut shelves: HashMap<String, String> = HashMap::new();
    let mut folder_ids = HashSet::new();
    for folder in folders {
        folder_ids.insert(folder.id.clone());
        shelves.entry(folder.name).or_insert(folder.id);
    }
    let now = edit_time();
    let mut added = 0;
    for item in items {
        if !known.insert(item.url.clone()) {
            continue;
        }
        let folder_id = match &item.folder {
            None => None,
            Some(name) => Some(match shelves.get(name) {
                Some(id) => id.clone(),
                None => {
                    // The same on every device, so two that import the same browser before they
                    // sync end up with one folder. The id is taken if that folder got a new name.
                    let mut id = bookmark_key(&format!("folder:{name}"))[..32].to_string();
                    if !folder_ids.insert(id.clone()) {
                        id = Uuid::new_v4().to_string();
                    }
                    folder_place += 1;
                    tx.execute(
                        "INSERT INTO bookmark_folders(id, name, parent_id, position, created_at, edited_at) VALUES(?1,?2,NULL,?3,?4,?5)",
                        params![id, name, folder_place, now, after_deletion(&tx, &id)?],
                    )?;
                    shelves.insert(name.clone(), id.clone());
                    order.push(BarOrderRef {
                        id: id.clone(),
                        folder: true,
                    });
                    id
                }
            }),
        };
        let id = Uuid::new_v4().to_string();
        let title = Some(item.title.as_str()).filter(|title| !title.is_empty());
        place += 1;
        tx.execute(
            "INSERT INTO bookmarks(id, url, title, favicon, folder_id, position, created_at, icon_only, edited_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                id,
                item.url,
                title.unwrap_or(&item.url),
                crate::utils::url::extract_favicon_url(&item.url),
                folder_id,
                place,
                now,
                title.is_none() && folder_id.is_none(),
                after_deletion(&tx, &bookmark_key(&item.url))?
            ],
        )?;
        if folder_id.is_none() {
            order.push(BarOrderRef { id, folder: false });
        }
        added += 1;
    }
    if added > 0 {
        save_bar_order(&tx, &order)?;
        if bookmarks_json(&tx)?.len() > most_bytes {
            return Ok(None);
        }
    }
    tx.commit()?;
    Ok(Some(added))
}

pub fn set_bookmark_favicon_for_url(
    conn: &Connection,
    url: &str,
    favicon: Option<&str>,
) -> Result<()> {
    let Some(favicon) = favicon.filter(|url| safe_url(url)) else {
        return Ok(());
    };
    conn.execute(
        "UPDATE bookmarks SET favicon = ?1 WHERE url = ?2",
        params![favicon, url],
    )?;
    Ok(())
}

pub fn rename_bookmark(conn: &Connection, id: &str, title: &str) -> Result<()> {
    conn.execute(
        "UPDATE bookmarks SET title = ?1, edited_at = MAX(edited_at + 1, ?3) WHERE id = ?2",
        params![title, id, edit_time()],
    )?;
    Ok(())
}

pub fn set_bookmark_icon_only(conn: &Connection, id: &str, icon_only: bool) -> Result<()> {
    conn.execute(
        "UPDATE bookmarks SET icon_only = ?1, edited_at = MAX(edited_at + 1, ?3) WHERE id = ?2",
        params![icon_only, id, edit_time()],
    )?;
    Ok(())
}

pub fn remove_bookmark_by_url(conn: &Connection, url: &str) -> Result<()> {
    let ids = conn
        .prepare_cached("SELECT id FROM bookmarks WHERE url = ?1")?
        .query_map([url], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    ids.iter().try_for_each(|id| remove_bookmark(conn, id))
}

pub fn remove_bookmark(conn: &Connection, id: &str) -> Result<()> {
    let removed: Option<(String, i64)> = conn
        .query_row(
            "DELETE FROM bookmarks WHERE id = ?1 RETURNING url, MAX(created_at, edited_at)",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((url, last_change)) = removed {
        if !is_bookmarked(conn, &url)? {
            note_bookmark_deleted(conn, &bookmark_key(&url), last_change)?;
        }
    }
    Ok(())
}

/// Reorder a bookmark to sit before `before_id` (or at the end when None). Rewrites every
/// bookmark's position to a normalized 0..N sequence reflecting the new order.
pub fn move_bookmark(conn: &Connection, id: &str, before_id: Option<&str>) -> Result<()> {
    let mut ids: Vec<String> = list_bookmarks(conn)?.into_iter().map(|b| b.id).collect();
    let Some(from) = ids.iter().position(|b| b == id) else {
        return Ok(());
    };
    let moved = ids.remove(from);
    let insert_at = before_id
        .and_then(|bid| ids.iter().position(|b| b == bid))
        .unwrap_or(ids.len());
    ids.insert(insert_at, moved);
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare_cached("UPDATE bookmarks SET position = ?1 WHERE id = ?2")?;
        for (pos, bid) in ids.iter().enumerate() {
            stmt.execute(params![pos as i32, bid])?;
        }
    }
    note_order_changed(&tx)?;
    tx.commit()?;
    Ok(())
}

pub fn is_bookmarked(conn: &Connection, url: &str) -> Result<bool> {
    let mut stmt = conn.prepare_cached("SELECT 1 FROM bookmarks WHERE url = ?1 LIMIT 1")?;
    Ok(stmt.exists([url])?)
}

pub fn list_bookmarks(conn: &Connection) -> Result<Vec<Bookmark>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, url, title, favicon, folder_id, position, created_at, icon_only, edited_at FROM bookmarks ORDER BY position ASC, created_at DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(Bookmark {
            id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            favicon: row.get(3)?,
            folder_id: row.get(4)?,
            position: row.get(5)?,
            created_at: row.get(6)?,
            icon_only: row.get(7)?,
            edited_at: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn search_bookmarks(conn: &Connection, q: &str) -> Result<Vec<Bookmark>> {
    let pattern = format!("%{}%", q);
    let mut stmt = conn.prepare(
        "SELECT id, url, title, favicon, folder_id, position, created_at, icon_only, edited_at FROM bookmarks WHERE title LIKE ?1 OR url LIKE ?1 ORDER BY position ASC, created_at DESC LIMIT 50"
    )?;
    let rows = stmt.query_map([&pattern], |row| {
        Ok(Bookmark {
            id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            favicon: row.get(3)?,
            folder_id: row.get(4)?,
            position: row.get(5)?,
            created_at: row.get(6)?,
            icon_only: row.get(7)?,
            edited_at: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BookmarkFolder {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub position: i32,
    pub created_at: i64,
    #[serde(default)]
    pub edited_at: i64,
}

pub fn add_bookmark_folder(conn: &Connection, name: &str) -> Result<BookmarkFolder> {
    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp_millis();
    let position: i32 = conn
        .query_row(
            "SELECT COALESCE(MIN(position), 0) - 1 FROM bookmark_folders",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    conn.execute(
        "INSERT INTO bookmark_folders(id, name, parent_id, position, created_at) VALUES(?1,?2,NULL,?3,?4)",
        params![id, name, position, now],
    )?;
    Ok(BookmarkFolder {
        id,
        name: name.to_string(),
        parent_id: None,
        position,
        created_at: now,
        edited_at: 0,
    })
}

pub fn list_bookmark_folders(conn: &Connection) -> Result<Vec<BookmarkFolder>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, parent_id, position, created_at, edited_at FROM bookmark_folders ORDER BY position ASC, created_at DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(BookmarkFolder {
            id: row.get(0)?,
            name: row.get(1)?,
            parent_id: row.get(2)?,
            position: row.get(3)?,
            created_at: row.get(4)?,
            edited_at: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn set_bookmark_folder(
    conn: &Connection,
    bookmark_id: &str,
    folder_id: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE bookmarks SET folder_id = ?1, edited_at = MAX(edited_at + 1, ?3) WHERE id = ?2",
        params![folder_id, bookmark_id, edit_time()],
    )?;
    Ok(())
}

pub fn delete_bookmark_folder(conn: &Connection, id: &str) -> Result<()> {
    conn.execute(
        "UPDATE bookmarks SET folder_id = NULL WHERE folder_id = ?1",
        [id],
    )?;
    let last_change: Option<i64> = conn
        .query_row(
            "DELETE FROM bookmark_folders WHERE id = ?1 RETURNING MAX(created_at, edited_at)",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    last_change.map_or(Ok(()), |at| note_bookmark_deleted(conn, id, at))
}

pub fn rename_bookmark_folder(conn: &Connection, id: &str, name: &str) -> Result<()> {
    conn.execute(
        "UPDATE bookmark_folders SET name = ?1, edited_at = MAX(edited_at + 1, ?3) WHERE id = ?2",
        params![name, id, edit_time()],
    )?;
    Ok(())
}

pub fn move_bookmark_folder(conn: &Connection, id: &str, before_id: Option<&str>) -> Result<()> {
    let mut ids: Vec<String> = list_bookmark_folders(conn)?
        .into_iter()
        .map(|f| f.id)
        .collect();
    let Some(from) = ids.iter().position(|f| f == id) else {
        return Ok(());
    };
    let moved = ids.remove(from);
    let insert_at = before_id
        .and_then(|bid| ids.iter().position(|f| f == bid))
        .unwrap_or(ids.len());
    ids.insert(insert_at, moved);
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt =
            tx.prepare_cached("UPDATE bookmark_folders SET position = ?1 WHERE id = ?2")?;
        for (pos, fid) in ids.iter().enumerate() {
            stmt.execute(params![pos as i32, fid])?;
        }
    }
    note_order_changed(&tx)?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub workspace_id: Option<String>,
    pub visited_at: i64,
    #[serde(default)]
    pub favicon: Option<String>,
    /// The device it was visited on. Empty: not recorded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
}

/// How many visits travel through the account. This computer keeps all of its own.
pub const HISTORY_LIMIT: i64 = 1000;

pub fn add_history(
    conn: &Connection,
    url: &str,
    title: &str,
    workspace_id: Option<&str>,
) -> Result<i64> {
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO history(url, title, workspace_id, visited_at, device) VALUES(?1,?2,?3,?4,?5)",
        params![url, title, workspace_id, now, device_id(conn)],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn set_favicon(conn: &Connection, domain: &str, favicon_url: &str) -> Result<()> {
    if domain.is_empty() || favicon_url.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO favicons(domain, favicon_url, data_uri, updated_at) VALUES(?1,?2,NULL,?3)
         ON CONFLICT(domain) DO UPDATE SET
            data_uri = CASE WHEN favicon_url = ?2 THEN data_uri ELSE NULL END,
            favicon_url=?2,
            updated_at=?3",
        params![domain, favicon_url, now],
    )?;
    Ok(())
}

pub fn set_favicon_data(
    conn: &Connection,
    domain: &str,
    favicon_url: &str,
    data_uri: &str,
) -> Result<()> {
    if domain.is_empty() || favicon_url.is_empty() || !data_uri.starts_with("data:image/") {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO favicons(domain, favicon_url, data_uri, updated_at) VALUES(?1,?2,?3,?4)
         ON CONFLICT(domain) DO UPDATE SET
            data_uri = CASE WHEN favicon_url = ?2 THEN ?3 ELSE data_uri END,
            updated_at = CASE WHEN favicon_url = ?2 THEN ?4 ELSE updated_at END",
        params![domain, favicon_url, data_uri, now],
    )?;
    Ok(())
}

pub fn favicon_cached(conn: &Connection, domain: &str, favicon_url: &str) -> Result<bool> {
    if domain.is_empty() || favicon_url.is_empty() {
        return Ok(false);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT 1 FROM favicons WHERE domain = ?1 AND favicon_url = ?2 AND data_uri LIKE 'data:image/%' LIMIT 1",
    )?;
    Ok(stmt.exists(params![domain, favicon_url])?)
}

pub fn favicons_for_domains<'a, I>(
    conn: &Connection,
    domains: I,
) -> std::collections::HashMap<String, String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut out = std::collections::HashMap::new();
    let Ok(mut stmt) = conn.prepare_cached(
        "SELECT favicon_url, data_uri FROM favicons \
         WHERE domain IN (?1, ?2) \
         ORDER BY domain = ?1 DESC LIMIT 1",
    ) else {
        return out;
    };
    for domain in domains {
        let key = domain.trim().to_ascii_lowercase();
        if key.is_empty() || out.contains_key(&key) {
            continue;
        }
        let alt = if let Some(bare) = key.strip_prefix("www.") {
            bare.to_string()
        } else {
            format!("www.{key}")
        };
        if let Ok(Some((url, data))) = stmt
            .query_row(params![&key, &alt], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .optional()
        {
            let icon = data.filter(|v| v.starts_with("data:image/")).unwrap_or(url);
            out.insert(key, icon);
        }
    }
    out
}

pub fn cached_favicon_data_for_domains(
    conn: &Connection,
    domains: &[String],
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(mut stmt) = conn.prepare_cached(
        "SELECT data_uri FROM favicons \
         WHERE domain IN (?1, ?2) AND data_uri LIKE 'data:image/%' \
         ORDER BY domain = ?1 DESC LIMIT 1",
    ) else {
        return out;
    };
    for domain in domains {
        let key = domain.trim().to_ascii_lowercase();
        if key.is_empty() || out.contains_key(&key) {
            continue;
        }
        let alt = if let Some(bare) = key.strip_prefix("www.") {
            bare.to_string()
        } else {
            format!("www.{key}")
        };
        if let Ok(Some(data)) = stmt
            .query_row(params![&key, &alt], |row| row.get::<_, String>(0))
            .optional()
        {
            out.insert(key, data);
        }
    }
    out
}

pub fn all_favicons(conn: &Connection) -> Result<std::collections::HashMap<String, String>> {
    let mut stmt = conn.prepare("SELECT domain, favicon_url, data_uri FROM favicons")?;
    let rows = stmt.query_map([], |row| {
        let url: String = row.get(1)?;
        let data: Option<String> = row.get(2)?;
        let icon = data.filter(|v| v.starts_with("data:image/")).unwrap_or(url);
        Ok((row.get::<_, String>(0)?, icon))
    })?;
    let mut map = std::collections::HashMap::new();
    for r in rows {
        let (d, u) = r?;
        map.insert(d, u);
    }
    Ok(map)
}

/// How the History page is filtered and sorted. It is saved as it is, so every field has a default
/// and an unknown word means the default too.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HistoryView {
    /// "today", "yesterday", "week", "month" or "custom". Anything else is all time.
    pub range: String,
    /// The first and last day of a custom range, as YYYY-MM-DD.
    pub from: String,
    pub to: String,
    /// None: every device. Empty: visits without a recorded device.
    pub device: Option<String>,
    pub site: String,
    /// "oldest" or "visits". Anything else is newest first.
    pub sort: String,
}

/// Which visits to show or delete. `start` up to but not including `end` is what `view.range` means
/// in the person's time zone, which only the page knows.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HistoryQuery {
    pub q: String,
    pub view: HistoryView,
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Only these visits, or only these pages. None: no such limit.
    pub ids: Option<Vec<i64>>,
    pub urls: Option<Vec<String>>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HistoryRow {
    #[serde(flatten)]
    pub entry: HistoryEntry,
    /// How many of the matching visits this row stands for.
    pub visits: i64,
}

/// The device to show: the recorded one, or this computer's guess. Empty: unknown.
macro_rules! shown_device {
    () => {
        "CASE WHEN device != '' THEN device WHEN guess = '?' THEN '' ELSE guess END"
    };
}
const DEVICE: &str = shown_device!();

/// Takes the values of `HistoryQuery::values` in that order.
const HISTORY_MATCHES: &str = concat!(
    "visited_at >= ?1 AND visited_at < ?2
    AND url NOT LIKE 'neura://%' AND url NOT LIKE 'about:%'
    AND (?3 IS NULL OR ",
    shown_device!(),
    " IN (SELECT value FROM json_each(?3)))
    AND (?4 = '' OR site_of(url) = ?4)
    AND (?5 IS NULL OR id IN (SELECT value FROM json_each(?5)))
    AND (?6 IS NULL OR url IN (SELECT value FROM json_each(?6)))
    AND NOT EXISTS (SELECT 1 FROM json_each(?7) WHERE instr(lower(title || ' ' || url), value) = 0)"
);

impl HistoryQuery {
    fn values(&self, conn: &Connection) -> [rusqlite::types::Value; 7] {
        // Every word has to be somewhere in the title or the address.
        let words: Vec<String> = self
            .q
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        [
            self.start.unwrap_or(i64::MIN).into(),
            self.end.unwrap_or(i64::MAX).into(),
            self.view
                .device
                .as_ref()
                .map(|id| json(&same_device(conn, id)))
                .into(),
            self.view.site.clone().into(),
            self.ids.as_ref().map(|ids| json(ids)).into(),
            self.urls.as_ref().map(|urls| json(urls)).into(),
            json(&words).into(),
        ]
    }

    /// Whether only the time decides.
    fn is_span(&self) -> bool {
        let view = &self.view;
        self.q.trim().is_empty()
            && view.device.is_none()
            && view.site.is_empty()
            && self.ids.is_none()
            && self.urls.is_none()
    }
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "[]".into())
}

fn history_entry(row: &rusqlite::Row) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        workspace_id: row.get(3)?,
        visited_at: row.get(4)?,
        device: row.get(5)?,
        favicon: None,
    })
}

pub fn list_history_page(
    conn: &Connection,
    query: &HistoryQuery,
    offset: i64,
    limit: i64,
) -> Result<Vec<HistoryRow>> {
    let (at, visits, rest) = match query.view.sort.as_str() {
        // The other columns come from the row with the newest visit.
        "visits" => (
            "MAX(visited_at)",
            "COUNT(*)",
            "GROUP BY url ORDER BY COUNT(*) DESC, MAX(visited_at) DESC",
        ),
        "oldest" => ("visited_at", "1", "ORDER BY visited_at, id"),
        _ => ("visited_at", "1", "ORDER BY visited_at DESC, id DESC"),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, url, title, workspace_id, {at}, {DEVICE}, {visits} FROM history
         WHERE {HISTORY_MATCHES} {rest} LIMIT {limit} OFFSET {offset}"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(query.values(conn)), |row| {
        Ok(HistoryRow {
            entry: history_entry(row)?,
            visits: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// How many rows `list_history_page` has in all, and how many visits they stand for.
pub fn count_history(conn: &Connection, query: &HistoryQuery) -> Result<(i64, i64)> {
    let rows = match query.view.sort.as_str() {
        "visits" => "COUNT(DISTINCT url)",
        _ => "COUNT(*)",
    };
    let sql = format!("SELECT {rows}, COUNT(*) FROM history WHERE {HISTORY_MATCHES}");
    let counts = conn
        .prepare_cached(&sql)?
        .query_row(rusqlite::params_from_iter(query.values(conn)), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    Ok(counts)
}

/// Every device and the most visited sites, each with its number of visits.
pub fn history_devices_and_sites(
    conn: &Connection,
) -> Result<(Vec<(String, i64)>, Vec<(String, i64)>)> {
    let list = |column: &str, order: &str| -> Result<Vec<(String, i64)>> {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {column}, COUNT(*) FROM history
             WHERE url NOT LIKE 'neura://%' AND url NOT LIKE 'about:%'
             GROUP BY 1 ORDER BY {order} DESC LIMIT 100"
        ))?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let mut sites = list("site_of(url)", "COUNT(*)")?;
    // Files on this computer have none.
    sites.retain(|(site, _)| !site.is_empty());
    Ok((list(DEVICE, "MAX(visited_at)")?, sites))
}

/// Deletes what the query matches, here and in the account. Returns the ids and the addresses.
/// A query without any limit deletes nothing: `clear_history` is for that.
pub fn delete_matching_history(
    conn: &Connection,
    query: &HistoryQuery,
) -> Result<Vec<(i64, String)>> {
    if query.is_span() && query.start.is_none() && query.end.is_none() {
        return Ok(Vec::new());
    }
    let tx = conn.unchecked_transaction()?;
    let deleted: Vec<(i64, String, i64)> = tx
        .prepare_cached(&format!(
            "DELETE FROM history WHERE {HISTORY_MATCHES} RETURNING id, url, visited_at"
        ))?
        .query_map(rusqlite::params_from_iter(query.values(conn)), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    if query.is_span() {
        // One marker for the whole time, which also covers visits that have not arrived here yet.
        note_history_deleted(&tx, query.start.unwrap_or(0), query.end.unwrap_or(i64::MAX))?;
    } else {
        for (_, _, at) in &deleted {
            note_history_deleted(&tx, *at, at + 1)?;
        }
    }
    tx.commit()?;
    Ok(deleted.into_iter().map(|(id, url, _)| (id, url)).collect())
}

pub fn delete_history_range(conn: &Connection, start_ms: i64, end_ms: i64) -> Result<Vec<String>> {
    let mut stmt = conn
        .prepare("DELETE FROM history WHERE visited_at >= ?1 AND visited_at < ?2 RETURNING url")?;
    let rows = stmt.query_map(params![start_ms, end_ms], |row| row.get(0))?;
    let mut seen = std::collections::HashSet::new();
    let mut urls = Vec::new();
    for url in rows {
        let url: String = url?;
        if seen.insert(url.clone()) {
            urls.push(url);
        }
    }
    Ok(urls)
}

pub fn update_history_title(conn: &Connection, id: i64, title: &str) -> Result<()> {
    conn.execute(
        "UPDATE history SET title = ?1 WHERE id = ?2",
        params![title, id],
    )?;
    Ok(())
}

pub fn list_history(conn: &Connection, limit: usize) -> Result<Vec<HistoryEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, url, title, workspace_id, visited_at, device FROM history ORDER BY visited_at DESC LIMIT ?1"
    )?;
    let rows = stmt.query_map([limit as i64], history_entry)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The address bar reads this on every key, so it looks at the newest 20,000 visits only: about 100
/// days at 200 a day. What is older is left out, even a page that was visited often. The History page
/// looks at everything.
/// NOT INDEXED keeps SQLite from walking the address index, which holds all visits.
const RECENT_HISTORY: &str = "id > (SELECT MAX(id) FROM history) - 20000";

/// Returns history entries ranked by frecency (visit count × recency decay).
/// When query is empty, returns the most-visited sites overall.
pub fn search_history_frecency(
    conn: &Connection,
    q: &str,
    limit: usize,
) -> Result<Vec<HistoryEntry>> {
    if q.is_empty() {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT MAX(id), url,
                    COALESCE(MAX(CASE WHEN title != '' THEN title ELSE NULL END), url),
                    NULL, MAX(visited_at), ''
             FROM history NOT INDEXED
             WHERE {RECENT_HISTORY}
               AND url NOT LIKE 'neura://%'
               AND url NOT LIKE 'about:%'
             GROUP BY url
             ORDER BY COUNT(*) * 1.0 / (1.0 + (strftime('%s','now') - MAX(visited_at)/1000) / 86400.0) DESC
             LIMIT ?1",
        ))?;
        let rows = stmt.query_map([limit as i64], history_entry)?;
        return Ok(rows.collect::<rusqlite::Result<_>>()?);
    }
    let pattern = format!("%{}%", q);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT MAX(id), url,
                COALESCE(MAX(CASE WHEN title != '' THEN title ELSE NULL END), url),
                NULL, MAX(visited_at), ''
         FROM history NOT INDEXED
         WHERE {RECENT_HISTORY}
               AND (url LIKE ?1 OR title LIKE ?1)
           AND url NOT LIKE 'neura://%'
           AND url NOT LIKE 'about:%'
         GROUP BY url
         ORDER BY COUNT(*) * 1.0 / (1.0 + (strftime('%s','now') - MAX(visited_at)/1000) / 86400.0) DESC
         LIMIT ?2",
    ))?;
    let rows = stmt.query_map(rusqlite::params![pattern, limit as i64], history_entry)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Debug, Clone)]
pub struct HistoryCandidate {
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub last: i64,
}

pub fn history_candidates(
    conn: &Connection,
    q: &str,
    limit: usize,
) -> Result<Vec<HistoryCandidate>> {
    if q.is_empty() {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT url,
                    COALESCE(MAX(CASE WHEN title != '' THEN title ELSE NULL END), url),
                    COUNT(*), MAX(visited_at)
             FROM history NOT INDEXED
             WHERE {RECENT_HISTORY}
               AND url NOT LIKE 'neura://%'
               AND url NOT LIKE 'about:%'
             GROUP BY url
             ORDER BY COUNT(*) * 1.0 / (1.0 + (strftime('%s','now') - MAX(visited_at)/1000) / 86400.0) DESC
             LIMIT ?1",
        ))?;
        let rows = stmt.query_map([limit as i64], |row| {
            Ok(HistoryCandidate {
                url: row.get(0)?,
                title: row.get(1)?,
                visits: row.get(2)?,
                last: row.get(3)?,
            })
        })?;
        return Ok(rows.collect::<rusqlite::Result<_>>()?);
    }
    let pattern = format!("%{}%", q);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT url,
                COALESCE(MAX(CASE WHEN title != '' THEN title ELSE NULL END), url),
                COUNT(*), MAX(visited_at)
         FROM history NOT INDEXED
         WHERE {RECENT_HISTORY}
               AND (url LIKE ?1 OR title LIKE ?1)
           AND url NOT LIKE 'neura://%'
           AND url NOT LIKE 'about:%'
         GROUP BY url
         ORDER BY COUNT(*) * 1.0 / (1.0 + (strftime('%s','now') - MAX(visited_at)/1000) / 86400.0) DESC
         LIMIT ?2",
    ))?;
    let rows = stmt.query_map(params![pattern, limit as i64], |row| {
        Ok(HistoryCandidate {
            url: row.get(0)?,
            title: row.get(1)?,
            visits: row.get(2)?,
            last: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Fast indexed prefix lookup for a specific host (`https://host/...`, `https://www.host/...`,
/// `http://host/...`, `http://www.host/...`) using `idx_history_url` range scans instead of a
/// full-table `LIKE '%host%'` scan.
pub fn history_candidates_for_host(
    conn: &Connection,
    host: &str,
    limit: usize,
) -> Result<Vec<HistoryCandidate>> {
    if host.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT url,
                COALESCE(MAX(CASE WHEN title != '' THEN title ELSE NULL END), url),
                COUNT(*), MAX(visited_at)
         FROM history
         WHERE url >= ?1 AND url < ?2
         GROUP BY url
         ORDER BY COUNT(*) * 1.0 / (1.0 + (strftime('%s','now') - MAX(visited_at)/1000) / 86400.0) DESC
         LIMIT ?3",
    )?;
    let prefixes = [
        format!("https://{host}"),
        format!("https://www.{host}"),
        format!("http://{host}"),
        format!("http://www.{host}"),
    ];
    for p in &prefixes {
        let upper = format!("{p}\u{10FFFF}");
        let rows = stmt.query_map(params![p, &upper, limit as i64], |row| {
            Ok(HistoryCandidate {
                url: row.get(0)?,
                title: row.get(1)?,
                visits: row.get(2)?,
                last: row.get(3)?,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
    }
    Ok(out)
}

pub fn history_stats(conn: &Connection, url: &str) -> Result<Option<HistoryCandidate>> {
    let mut stmt = conn.prepare(
        "SELECT url,
                COALESCE(MAX(CASE WHEN title != '' THEN title ELSE NULL END), url),
                COUNT(*), MAX(visited_at)
         FROM history WHERE url = ?1 GROUP BY url",
    )?;
    let mut rows = stmt.query([url])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(HistoryCandidate {
        url: row.get(0)?,
        title: row.get(1)?,
        visits: row.get(2)?,
        last: row.get(3)?,
    }))
}

pub fn clear_history(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM history", [])?;
    note_history_deleted(conn, 0, i64::MAX)
}

fn download_status_to_str(status: &DownloadStatus) -> &'static str {
    match status {
        DownloadStatus::Pending => "pending",
        DownloadStatus::Downloading => "downloading",
        DownloadStatus::Paused => "paused",
        DownloadStatus::Complete => "complete",
        DownloadStatus::Failed => "failed",
        DownloadStatus::Cancelled => "cancelled",
        DownloadStatus::Review => "review",
    }
}

fn download_status_from_str(status: &str) -> DownloadStatus {
    match status {
        "downloading" => DownloadStatus::Downloading,
        "paused" => DownloadStatus::Paused,
        "complete" => DownloadStatus::Complete,
        "failed" => DownloadStatus::Failed,
        "cancelled" => DownloadStatus::Cancelled,
        "review" => DownloadStatus::Review,
        _ => DownloadStatus::Pending,
    }
}

pub fn save_download(conn: &Connection, download: &Download) -> Result<()> {
    if download.incognito {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO downloads(id, url, filename, local_path, mime_type, total_bytes, received_bytes, status, started_at, completed_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(id) DO UPDATE SET
           url=excluded.url,
           filename=excluded.filename,
           local_path=excluded.local_path,
           mime_type=excluded.mime_type,
           total_bytes=excluded.total_bytes,
           received_bytes=excluded.received_bytes,
           status=excluded.status,
           started_at=excluded.started_at,
           completed_at=excluded.completed_at",
        params![
            download.id,
            download.url,
            download.filename,
            download.local_path,
            download.mime_type,
            download.total_bytes.map(|v| v as i64),
            download.received_bytes as i64,
            download_status_to_str(&download.status),
            download.started_at,
            download.completed_at,
        ],
    )?;
    Ok(())
}

pub fn list_downloads(conn: &Connection, limit: usize) -> Result<Vec<Download>> {
    let mut stmt = conn.prepare(
        "SELECT id, url, filename, local_path, mime_type, total_bytes, received_bytes, status, started_at, completed_at
         FROM downloads ORDER BY started_at DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |row| {
        let total_bytes: Option<i64> = row.get(5)?;
        let received_bytes: i64 = row.get(6)?;
        let status: String = row.get(7)?;
        Ok(Download {
            id: row.get(0)?,
            url: row.get(1)?,
            filename: row.get(2)?,
            local_path: row.get(3)?,
            mime_type: row.get(4)?,
            total_bytes: total_bytes.map(|v| v.max(0) as u64),
            received_bytes: received_bytes.max(0) as u64,
            status: download_status_from_str(&status),
            started_at: row.get(8)?,
            completed_at: row.get(9)?,
            incognito: false,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_download(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
    Ok(())
}

pub fn clear_downloads(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM downloads", [])?;
    Ok(())
}

pub fn fail_stale_downloads(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT id, local_path FROM downloads WHERE status IN ('downloading','pending','paused') AND local_path IS NOT NULL",
    )?;
    let parts = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, path) in parts {
        let path = std::path::Path::new(&path);
        let _ = std::fs::remove_file(crate::browser::downloads::part_path(path, &id));
    }
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute(
        "UPDATE downloads SET status = 'failed', completed_at = ?1 WHERE status IN ('downloading','pending','paused')",
        params![now],
    )?;
    Ok(())
}

pub fn seed_search_engines(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut ins = tx.prepare_cached(
            "INSERT OR IGNORE INTO search_engines(id, name, url_template, shortcut, is_default, is_builtin, icon, position) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        )?;
        let mut upd = tx.prepare_cached(
            "UPDATE search_engines SET name = ?2, url_template = ?3, shortcut = ?4, is_builtin = ?5, icon = ?6, position = ?7 WHERE id = ?1",
        )?;
        for (pos, engine) in SearchEngine::builtin_engines().iter().enumerate() {
            ins.execute(params![
                engine.id,
                engine.name,
                engine.url_template,
                engine.shortcut,
                engine.is_default,
                engine.is_builtin,
                engine.icon,
                pos as i64
            ])?;
            upd.execute(params![
                engine.id,
                engine.name,
                engine.url_template,
                engine.shortcut,
                engine.is_builtin,
                engine.icon,
                pos as i64
            ])?;
        }
    }
    let default_id: Option<String> = tx
        .query_row(
            "SELECT id FROM search_engines WHERE is_default = 1 LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    if default_id.as_deref().is_none() || default_id.as_deref() == Some("duckduckgo") {
        tx.execute("UPDATE search_engines SET is_default = 0", [])?;
        tx.execute(
            "UPDATE search_engines SET is_default = 1 WHERE id = ?1",
            ["google"],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn list_search_engines(conn: &Connection) -> Result<Vec<SearchEngine>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, name, url_template, shortcut, is_default, is_builtin, icon FROM search_engines ORDER BY position ASC"
    )?;
    let rows = stmt.query_map([], |row| {
        let is_default: i64 = row.get(4)?;
        let is_builtin: i64 = row.get(5)?;
        Ok(SearchEngine {
            id: row.get(0)?,
            name: row.get(1)?,
            url_template: row.get(2)?,
            shortcut: row.get(3)?,
            is_default: is_default != 0,
            is_builtin: is_builtin != 0,
            icon: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get_default_search_engine(conn: &Connection) -> Result<Option<SearchEngine>> {
    let engines = list_search_engines(conn)?;
    Ok(engines.into_iter().find(|e| e.is_default))
}

pub fn set_default_search_engine(conn: &Connection, id: &str) -> Result<()> {
    // Update both flags atomically so other windows see a complete default selection.
    conn.execute(
        "UPDATE search_engines SET is_default = (id = ?1)
         WHERE is_default != (id = ?1) AND EXISTS (SELECT 1 FROM search_engines WHERE id = ?1)",
        [id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{database, migrations};

    fn titles(conn: &Connection, query: &HistoryQuery) -> String {
        let rows = list_history_page(conn, query, 0, 100).unwrap();
        assert_eq!(count_history(conn, query).unwrap().0, rows.len() as i64);
        rows.into_iter().map(|row| row.entry.title).collect()
    }

    /// Seven years at 200 pages a day. Run with `--ignored --nocapture` to see the times.
    #[test]
    #[ignore = "takes a while"]
    fn a_long_history_stays_fast() {
        let conn = crate::storage::database::in_memory().unwrap();
        crate::storage::migrations::run(&conn).unwrap();
        let sites = [
            "youtube.com",
            "github.com",
            "docs.google.com",
            "news.test",
            "reddit.com",
        ];
        let now = chrono::Utc::now().timestamp_millis();
        let tx = conn.unchecked_transaction().unwrap();
        {
            let mut add = tx
                .prepare("INSERT INTO history(url, title, visited_at, synced, device) VALUES(?1,?2,?3,1,'me')")
                .unwrap();
            for n in 0..500_000i64 {
                // Every other visit is to a page seen before.
                let page = if n % 2 == 0 { n % 5000 } else { n };
                let site = sites[(page % 5) as usize];
                let url = format!(
                    "https://www.{site}/watch/{page}?list=PL{}&index=4",
                    page * 7919
                );
                let title = format!("Some page title number {page} on {site}");
                add.execute(params![url, title, now - n * 430_000]).unwrap();
            }
        }
        tx.commit().unwrap();
        let time = |name: &str, run: &dyn Fn()| {
            run();
            let start = std::time::Instant::now();
            run();
            println!("{name:28}{:>7} ms", start.elapsed().as_millis());
        };
        let ask = |q: &str, sort: &str, site: &str| HistoryQuery {
            q: q.into(),
            view: HistoryView {
                sort: sort.into(),
                site: site.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        time("address bar, empty", &|| {
            drop(history_candidates(&conn, "", 30).unwrap())
        });
        time("address bar, one letter", &|| {
            drop(history_candidates(&conn, "g", 300).unwrap())
        });
        time("address bar, word", &|| {
            drop(history_candidates(&conn, "github", 300).unwrap())
        });
        time("address bar, host", &|| {
            drop(history_candidates_for_host(&conn, "github.com", 300).unwrap())
        });
        let model = crate::browser::omnibox::load(&conn);
        for q in ["", "g", "github"] {
            time(&format!("address bar as a whole, {q:?}"), &|| {
                drop(crate::browser::omnibox::suggest(&conn, &model, q, &[], 8))
            });
        }
        time("suggestions", &|| {
            drop(search_history_frecency(&conn, "git", 30).unwrap())
        });
        time("devices and sites", &|| {
            drop(history_devices_and_sites(&conn).unwrap())
        });
        for (name, query) in [
            ("all", ask("", "", "")),
            ("search", ask("number 77", "", "")),
            ("site", ask("", "", "github.com")),
            ("most visited", ask("", "visits", "")),
        ] {
            time(&format!("page, {name}"), &|| {
                drop(list_history_page(&conn, &query, 0, 100).unwrap())
            });
            time(&format!("count, {name}"), &|| {
                count_history(&conn, &query).unwrap();
            });
        }
        time("page, far down", &|| {
            drop(list_history_page(&conn, &ask("", "", ""), 100_000, 100).unwrap())
        });
        time("waiting visits", &|| {
            crate::storage::cloud_merge::waiting_visits(&conn);
        });
        time("synced record", &|| {
            drop(crate::storage::cloud_merge::history_json(&conn).unwrap())
        });
        time("start", &|| crate::storage::migrations::run(&conn).unwrap());
    }

    #[test]
    fn history_filters_work_alone_and_together() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        for (title, url, at, device) in [
            ("A", "https://www.shop.test/red-shoes", 10, "pc"),
            ("B", "https://shop.test/blue_shoes", 20, "phone"),
            ("C", "https://news.test/100%25", 30, "phone"),
            ("D", "https://m.shop.test/red", 40, ""),
            ("A", "https://www.shop.test/red-shoes", 50, "phone"),
            ("X", "neura://settings", 60, "pc"),
        ] {
            conn.execute(
                "INSERT INTO history(url, title, visited_at, device) VALUES(?1,?2,?3,?4)",
                params![url, title, at, device],
            )
            .unwrap();
        }
        let all = HistoryQuery::default();
        let with = |change: &dyn Fn(&mut HistoryQuery)| {
            let mut query = all.clone();
            change(&mut query);
            query
        };
        let sorted = |sort: &str| with(&|q| q.view.sort = sort.into());
        assert_eq!(titles(&conn, &all), "ADCBA");
        assert_eq!(titles(&conn, &sorted("a newer word")), "ADCBA");
        assert_eq!(titles(&conn, &sorted("oldest")), "ABCDA");
        assert_eq!(titles(&conn, &sorted("visits")), "ADCB");
        let top = &list_history_page(&conn, &sorted("visits"), 0, 1).unwrap()[0];
        assert_eq!((top.visits, top.entry.visited_at), (2, 50));

        let find = |words: &str| with(&|q| q.q = words.into());
        assert_eq!(titles(&conn, &find("SHOES  shop")), "ABA");
        assert_eq!(titles(&conn, &find("%")), "C");
        assert_eq!(titles(&conn, &find("e_s")), "B");
        let device = |id: &str| with(&|q| q.view.device = Some(id.into()));
        assert_eq!(titles(&conn, &device("phone")), "ACB");
        assert_eq!(titles(&conn, &device("")), "D");
        let site = with(&|q| q.view.site = "shop.test".into());
        assert_eq!(titles(&conn, &site), "ABA");
        let some = with(&|q| {
            q.view = HistoryView {
                device: Some("phone".into()),
                ..site.view.clone()
            };
            (q.start, q.end) = (Some(20), Some(50));
        });
        assert_eq!(titles(&conn, &some), "B");

        // Deleting takes only what is shown, and one marker covers a plain time span.
        assert!(delete_matching_history(&conn, &all).unwrap().is_empty());
        let none = with(&|q| q.ids = Some(vec![]));
        assert!(delete_matching_history(&conn, &none).unwrap().is_empty());
        assert_eq!(delete_matching_history(&conn, &some).unwrap().len(), 1);
        assert_eq!(titles(&conn, &all), "ADCA");
        let day = with(&|q| (q.start, q.end) = (Some(25), Some(45)));
        assert_eq!(delete_matching_history(&conn, &day).unwrap().len(), 2);
        let page = with(&|q| q.urls = Some(vec!["https://www.shop.test/red-shoes".into()]));
        assert_eq!(delete_matching_history(&conn, &page).unwrap().len(), 2);
        assert_eq!(titles(&conn, &all), "");
        let mut stmt = conn
            .prepare("SELECT start_ms, end_ms FROM history_deletions ORDER BY 1")
            .unwrap();
        let marks = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let marks: Vec<(i64, i64)> = marks.map(|m| m.unwrap()).collect();
        assert_eq!(marks, [(10, 11), (20, 21), (25, 45), (50, 51)]);
    }

    #[test]
    fn save_session_writes_workspace_table_read_at_startup() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut ws = Workspace::default();
        ws.accent_color = "#3b82f6".to_string();
        let tab = Tab::new(ws.id.clone(), "https://example.com");

        save_session(&conn, &[ws.clone()], &ws.id, &[tab.clone()], Some(&tab.id)).unwrap();

        let saved = list_workspaces(&conn).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, ws.id);
        assert_eq!(saved[0].accent_color, "#3b82f6");
    }

    #[test]
    fn session_keeps_local_file_tabs() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let ws = Workspace::default();
        let pdf = Tab::new(ws.id.clone(), "file:///C:/Docs/R%C3%A9sum%C3%A9.pdf");
        let bad = Tab::new(ws.id.clone(), "javascript:alert(1)");

        save_session(
            &conn,
            &[ws.clone()],
            &ws.id,
            &[pdf.clone(), bad],
            Some(&pdf.id),
        )
        .unwrap();
        let saved = load_session(&conn).unwrap().unwrap();

        assert_eq!(saved.tabs.len(), 1);
        assert_eq!(saved.tabs[0].url, pdf.url);
    }

    #[test]
    fn session_round_trips_browser_state() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let ws = Workspace::default();
        let mut tab = Tab::new(ws.id.clone(), "https://example.com");
        tab.title = "Example".to_string();
        tab.pinned = true;
        tab.back_stack = vec![Tab::new_tab_url().to_string()];
        tab.forward_stack = vec!["https://neuraspheres.com".to_string()];
        tab.sync_nav_flags();

        save_session(&conn, &[ws.clone()], &ws.id, &[tab.clone()], Some(&tab.id)).unwrap();
        let saved = load_session(&conn).unwrap().unwrap();

        assert_eq!(saved.active_workspace_id, ws.id);
        assert_eq!(saved.active_tab_id, Some(tab.id.clone()));
        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.tabs.len(), 1);
        assert_eq!(saved.tabs[0].url, "https://example.com");
        assert_eq!(saved.tabs[0].title, "Example");
        assert!(saved.tabs[0].pinned);
        assert_eq!(saved.tabs[0].back_stack, vec![Tab::new_tab_url()]);
        assert_eq!(
            saved.tabs[0].forward_stack,
            vec!["https://neuraspheres.com"]
        );
    }

    #[test]
    fn session_filters_unsafe_restore_urls() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let ws = Workspace::default();
        let bad = Tab::new(ws.id.clone(), "javascript:alert(1)");
        let good = Tab::new(ws.id.clone(), "https://neuraspheres.com");

        save_session(
            &conn,
            &[ws.clone()],
            &ws.id,
            &[bad.clone(), good.clone()],
            Some(&bad.id),
        )
        .unwrap();
        let saved = load_session(&conn).unwrap().unwrap();

        assert_eq!(saved.tabs.len(), 1);
        assert_eq!(saved.tabs[0].id, good.id);
        assert_eq!(saved.active_tab_id, Some(good.id));
    }

    #[test]
    fn session_filters_incognito_state() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let normal_ws = Workspace::default();
        let private_ws = Workspace::new("Private", true, None);
        let normal_tab = Tab::new(normal_ws.id.clone(), "https://neuraspheres.com");
        let private_tab = Tab::new(private_ws.id.clone(), "https://google.com");

        save_session(
            &conn,
            &[normal_ws.clone(), private_ws.clone()],
            &private_ws.id,
            &[normal_tab.clone(), private_tab.clone()],
            Some(&private_tab.id),
        )
        .unwrap();
        let saved = load_session(&conn).unwrap().unwrap();

        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.workspaces[0].id, normal_ws.id);
        assert_eq!(saved.tabs.len(), 1);
        assert_eq!(saved.tabs[0].id, normal_tab.id);
        assert_eq!(saved.active_workspace_id, normal_ws.id);
        assert_eq!(saved.active_tab_id, Some(normal_tab.id));
    }

    #[test]
    fn bookmark_stores_and_updates_favicon() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();

        add_bookmark(
            &conn,
            "https://mail.google.com/mail/u/0/",
            "Gmail",
            Some("https://ssl.gstatic.com/ui/v1/icons/mail/rfr/gmail.ico"),
            None,
        )
        .unwrap();
        let saved = list_bookmarks(&conn).unwrap();
        assert_eq!(
            saved[0].favicon.as_deref(),
            Some("https://ssl.gstatic.com/ui/v1/icons/mail/rfr/gmail.ico")
        );

        set_bookmark_favicon_for_url(
            &conn,
            "https://mail.google.com/mail/u/0/",
            Some("https://www.gstatic.com/images/branding/product/1x/gmail_2020q4_32dp.png"),
        )
        .unwrap();
        let updated = list_bookmarks(&conn).unwrap();
        assert_eq!(
            updated[0].favicon.as_deref(),
            Some("https://www.gstatic.com/images/branding/product/1x/gmail_2020q4_32dp.png")
        );
    }

    #[test]
    fn favicon_cache_prefers_data_and_resets_on_url_change() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();

        set_favicon(&conn, "youtube.com", "https://youtube.com/favicon.ico").unwrap();
        assert!(!favicon_cached(&conn, "youtube.com", "https://youtube.com/favicon.ico").unwrap());
        set_favicon_data(
            &conn,
            "youtube.com",
            "https://youtube.com/favicon.ico",
            "data:image/png;base64,abc",
        )
        .unwrap();
        assert!(favicon_cached(&conn, "youtube.com", "https://youtube.com/favicon.ico").unwrap());
        assert_eq!(
            all_favicons(&conn)
                .unwrap()
                .get("youtube.com")
                .map(String::as_str),
            Some("data:image/png;base64,abc")
        );
        set_favicon(&conn, "youtube.com", "https://youtube.com/new.ico").unwrap();
        assert_eq!(
            all_favicons(&conn)
                .unwrap()
                .get("youtube.com")
                .map(String::as_str),
            Some("https://youtube.com/new.ico")
        );
    }

    #[test]
    fn cached_favicon_data_for_domains_matches_www_and_skips_uncached() {
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();

        set_favicon(
            &conn,
            "www.youtube.com",
            "https://www.youtube.com/favicon.ico",
        )
        .unwrap();
        set_favicon_data(
            &conn,
            "www.youtube.com",
            "https://www.youtube.com/favicon.ico",
            "data:image/png;base64,yt",
        )
        .unwrap();
        set_favicon(&conn, "github.com", "https://github.com/favicon.ico").unwrap();

        let map = cached_favicon_data_for_domains(
            &conn,
            &["youtube.com".to_string(), "github.com".to_string()],
        );
        assert_eq!(
            map.get("youtube.com").map(String::as_str),
            Some("data:image/png;base64,yt")
        );
        assert!(!map.contains_key("github.com"));
    }
}
