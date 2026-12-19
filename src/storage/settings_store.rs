use anyhow::Result;
use rusqlite::Connection;
use serde::{de::DeserializeOwned, Serialize};

pub fn get_raw(conn: &Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached("SELECT value FROM settings WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        Ok(Some(row.get(0)?))
    } else {
        Ok(None)
    }
}

pub fn get<T: DeserializeOwned>(conn: &Connection, key: &str) -> Result<Option<T>> {
    let Some(value) = get_raw(conn, key)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(&value)?))
}

pub fn set<T: Serialize>(conn: &Connection, key: &str, value: &T) -> Result<()> {
    let json = serde_json::to_string(value)?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2",
    )?;
    stmt.execute([key, &json])?;
    Ok(())
}

pub fn delete(conn: &Connection, key: &str) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM settings WHERE key = ?1")?;
    stmt.execute([key])?;
    Ok(())
}
