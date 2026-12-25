use anyhow::Result;
use rusqlite::Connection;

pub fn run(conn: &Connection) -> Result<()> {
    add_functions(conn)?;
    conn.execute_batch(SCHEMA)?;
    // Add is_incognito column if it doesn't exist (existing databases).
    let _ = conn.execute_batch(
        "ALTER TABLE workspaces ADD COLUMN is_incognito INTEGER NOT NULL DEFAULT 0;",
    );
    let _ = conn
        .execute_batch("ALTER TABLE bookmarks ADD COLUMN icon_only INTEGER NOT NULL DEFAULT 0;");
    let _ = conn.execute_batch("ALTER TABLE bookmarks ADD COLUMN favicon TEXT;");
    let _ = conn.execute_batch("ALTER TABLE favicons ADD COLUMN data_uri TEXT;");
    add_missing_https(conn)?;
    // Whether the synced history has this visit. See cloud_merge.rs.
    let synced =
        conn.execute_batch("ALTER TABLE history ADD COLUMN synced INTEGER NOT NULL DEFAULT 0;");
    // Which device the page was visited on, and a guess for this computer only. See cloud_merge.rs.
    let tx = conn.unchecked_transaction()?;
    let first = tx.execute_batch("ALTER TABLE history ADD COLUMN device TEXT NOT NULL DEFAULT '';");
    let guess = tx.execute_batch("ALTER TABLE history ADD COLUMN guess TEXT NOT NULL DEFAULT '';");
    if guess.is_ok() {
        super::cloud_merge::place_old_visits(&tx, first.is_ok() && synced.is_err())?;
    }
    tx.commit()?;
    // Find what still has to be uploaded or placed without reading the whole history.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_history_waiting ON history(visited_at DESC) WHERE synced = 0;
        CREATE INDEX IF NOT EXISTS idx_history_unplaced ON history(id) WHERE guess = '?';",
    )?;
    // When the user last changed it, for sync. 0: not since this column exists.
    for table in ["bookmarks", "bookmark_folders"] {
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN edited_at INTEGER NOT NULL DEFAULT 0;"
        ));
    }
    let _ = conn.execute_batch(
        "ALTER TABLE ai_chat_messages ADD COLUMN attachments_json TEXT NOT NULL DEFAULT '[]';",
    );
    Ok(())
}

/// `site_of(url)`: the site of a page as the History page names it, without `www.`.
pub fn add_functions(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    Ok(conn.create_scalar_function("site_of", 1, flags, |ctx| {
        let url = ctx.get_raw(0).as_str()?;
        let site = |host: &str| host.strip_prefix("www.").unwrap_or(host).to_string();
        if let Some(host) = plain_host(url) {
            return Ok(site(host));
        }
        let parsed = url::Url::parse(url).ok();
        Ok(site(
            parsed.as_ref().and_then(|u| u.host_str()).unwrap_or(""),
        ))
    })?)
}

/// The host of an ordinary web address. Reading it whole takes much longer, and the History page
/// asks for the host of every visit. None: not that simple.
fn plain_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = &rest[..rest.find('/')?];
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-';
    let is_name = host.bytes().any(|b| b.is_ascii_lowercase()) && !host.contains("xn--");
    (is_name && host.bytes().all(plain)).then_some(host)
}

/// Bookmarks saved from dragged text could lack `https://`, which kept them from opening and syncing.
fn add_missing_https(conn: &Connection) -> Result<()> {
    let bare = conn
        .prepare("SELECT id, url FROM bookmarks WHERE url NOT LIKE '%://%'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    for (id, url) in bare {
        if let Some(url) = crate::utils::url::web_address(&url) {
            conn.execute("UPDATE bookmarks SET url = ?1 WHERE id = ?2", [url, id])?;
        }
    }
    Ok(())
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    icon TEXT NOT NULL DEFAULT '📁',
    accent_color TEXT NOT NULL DEFAULT '#8b5cf6',
    position INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    is_incognito INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS tabs (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT 'New Tab',
    pinned INTEGER NOT NULL DEFAULT 0,
    is_essential INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    last_active_at INTEGER NOT NULL,
    FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS bookmarks (
    id TEXT PRIMARY KEY NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL,
    folder_id TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    icon_only INTEGER NOT NULL DEFAULT 0,
    favicon TEXT,
    FOREIGN KEY (folder_id) REFERENCES bookmark_folders(id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS bookmark_folders (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    parent_id TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

-- What was deleted, so that sync does not bring it back. See cloud_merge.rs.
CREATE TABLE IF NOT EXISTS bookmark_deletions (
    key TEXT PRIMARY KEY NOT NULL,
    deleted_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS history_deletions (
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    PRIMARY KEY (start_ms, end_ms)
);

CREATE TABLE IF NOT EXISTS history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    workspace_id TEXT,
    visited_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_url ON history(url);
CREATE INDEX IF NOT EXISTS idx_history_visited ON history(visited_at DESC);
CREATE INDEX IF NOT EXISTS idx_history_url_visited_title ON history(url, visited_at DESC, title);

CREATE TABLE IF NOT EXISTS favicons (
    domain TEXT PRIMARY KEY NOT NULL,
    favicon_url TEXT NOT NULL,
    data_uri TEXT,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS downloads (
    id TEXT PRIMARY KEY NOT NULL,
    url TEXT NOT NULL,
    filename TEXT NOT NULL,
    local_path TEXT,
    mime_type TEXT,
    total_bytes INTEGER,
    received_bytes INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    started_at INTEGER NOT NULL,
    completed_at INTEGER
);

CREATE TABLE IF NOT EXISTS search_engines (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    url_template TEXT NOT NULL,
    shortcut TEXT,
    is_default INTEGER NOT NULL DEFAULT 0,
    is_builtin INTEGER NOT NULL DEFAULT 0,
    icon TEXT NOT NULL DEFAULT '🔍',
    position INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS ai_chat_sessions (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL DEFAULT 'New Chat',
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    page_url TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS ai_chat_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL,
    FOREIGN KEY (session_id) REFERENCES ai_chat_sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS ai_providers (
    id TEXT PRIMARY KEY NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    base_url TEXT,
    model TEXT NOT NULL,
    temperature REAL NOT NULL DEFAULT 0.7,
    max_tokens INTEGER NOT NULL DEFAULT 2048
);

CREATE TABLE IF NOT EXISTS keyboard_shortcuts (
    action TEXT PRIMARY KEY NOT NULL,
    shortcut TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS credentials (
    id TEXT PRIMARY KEY NOT NULL,
    origin TEXT NOT NULL,
    username TEXT NOT NULL,
    password TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_used INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_credentials_origin ON credentials(origin);
CREATE UNIQUE INDEX IF NOT EXISTS idx_credentials_origin_user ON credentials(origin, username);

-- Kept only while passwords sync, so other devices delete them too.
CREATE TABLE IF NOT EXISTS password_deletions (
    origin TEXT NOT NULL,
    username TEXT NOT NULL,
    deleted_at INTEGER NOT NULL,
    PRIMARY KEY (origin, username)
);

CREATE TABLE IF NOT EXISTS omnibox_learn (
    prefix TEXT NOT NULL,
    url TEXT NOT NULL,
    picks INTEGER NOT NULL DEFAULT 0,
    last_pick INTEGER NOT NULL,
    PRIMARY KEY (prefix, url)
);
CREATE INDEX IF NOT EXISTS idx_omnibox_prefix ON omnibox_learn(prefix);

CREATE TABLE IF NOT EXISTS omnibox_prefs (
    site TEXT PRIMARY KEY,
    pinned INTEGER NOT NULL DEFAULT 0,
    blocked INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_bookmarks_url ON bookmarks(url);
CREATE INDEX IF NOT EXISTS idx_bookmarks_pos ON bookmarks(position, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_downloads_started ON downloads(started_at DESC);
CREATE INDEX IF NOT EXISTS idx_tabs_workspace ON tabs(workspace_id, position);
CREATE INDEX IF NOT EXISTS idx_ai_chat_messages_session ON ai_chat_messages(session_id, id);
CREATE INDEX IF NOT EXISTS idx_omnibox_learn_rank ON omnibox_learn(picks DESC, last_pick DESC);
"#;

#[cfg(test)]
mod tests {
    use crate::storage::{database, repositories::*, settings_store};

    #[test]
    fn site_of_agrees_with_the_url_parser() {
        let conn = crate::storage::database::in_memory().unwrap();
        super::run(&conn).unwrap();
        for url in [
            "https://www.a.test/b?c=https://d.test/",
            "http://a-b.test/",
            "https://a.test",
            "https://a.test?q=/",
            "https://A.Test/",
            "https://user:pw@www.a.test/",
            "http://localhost:3000/x",
            "http://127.0.0.1/",
            "http://[::1]:80/",
            "https://m\u{fc}ller.test/",
            "https://xn--mller-kva.test/",
            "https://www./",
            "file:///C:/a.html",
            "mailto:a@b.test",
            "no address",
        ] {
            let site: String = conn
                .query_row("SELECT site_of(?1)", [url], |row| row.get(0))
                .unwrap();
            let host = url::Url::parse(url).ok();
            let host = host.as_ref().and_then(|u| u.host_str()).unwrap_or("");
            assert_eq!(site, host.strip_prefix("www.").unwrap_or(host), "{url}");
        }
    }

    #[test]
    fn waiting_visits_are_found_by_index() {
        let conn = crate::storage::database::in_memory().unwrap();
        super::run(&conn).unwrap();
        for sql in [
            "SELECT COUNT(*) FROM history WHERE synced = 0",
            "SELECT url FROM history WHERE synced = 0 ORDER BY visited_at DESC LIMIT 40",
            "UPDATE history SET synced = 1 WHERE synced = 0 AND visited_at <= 5",
        ] {
            let plan: String = conn
                .query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [], |row| row.get(3))
                .unwrap();
            assert!(plan.contains("idx_history_waiting"), "{sql}: {plan}");
        }
    }

    /// The history of Ventus 1.0.48, and settings a newer or older Ventus may have left.
    #[test]
    fn an_update_keeps_the_history_and_its_filters() {
        let conn = database::in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
            CREATE TABLE history (id INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '', workspace_id TEXT, visited_at INTEGER NOT NULL,
                synced INTEGER NOT NULL DEFAULT 0);
            INSERT INTO settings VALUES('sync_device', '"me"'),
                ('history_view', '{"range":"week","site":"a.test","from_a_newer_ventus":1}');
            INSERT INTO history(url, title, visited_at, synced)
                VALUES('https://a.test/', 'A', 1, 1), ('https://b.test/', 'B', 9, 1),
                    ('https://c.test/', 'C', 8, 1), ('https://d.test/', 'D', 7, 0);"#,
        )
        .unwrap();
        for _ in 0..2 {
            super::run(&conn).unwrap();
            let kept: Vec<_> = list_history(&conn, 9)
                .unwrap()
                .into_iter()
                .map(|e| (e.title, e.device))
                .collect();
            // C came from another device. D was still waiting for its upload, so it is from here.
            let expected =
                [("B", ""), ("C", ""), ("D", "me"), ("A", "me")].map(|(t, d)| (t.into(), d.into()));
            assert_eq!(kept, expected);
        }
        let view: HistoryView = settings_store::get(&conn, "history_view").unwrap().unwrap();
        assert_eq!(
            (view.range.as_str(), view.site.as_str()),
            ("week", "a.test")
        );
        assert_eq!(view.device, None);
    }
}
