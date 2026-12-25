use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::{crypto, password_vault};

#[derive(Serialize, Clone)]
pub struct Credential {
    pub id: String,
    pub origin: String,
    pub username: String,
    pub password: String,
    pub updated_at: i64,
    pub last_used: i64,
}

#[derive(Serialize, Clone)]
pub struct CredentialSummary {
    pub id: String,
    pub origin: String,
    pub username: String,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Origin a credential belongs to, taken from the page URL WebView2 reports.
/// Never use an origin the page sends itself: any site could claim another site's origin.
pub fn page_origin(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

/// A strong random password: 16 characters (about 94 bits), at least one lowercase,
/// uppercase, digit and symbol. Look-alike characters (0 O o 1 l I) are left out, and the
/// symbols are ones sign-up forms almost always accept.
pub fn generate() -> String {
    use rand::{rngs::OsRng, seq::SliceRandom};
    const SETS: [&[u8]; 4] = [
        b"abcdefghijkmnpqrstuvwxyz",
        b"ABCDEFGHJKLMNPQRSTUVWXYZ",
        b"23456789",
        b"-_.:!",
    ];
    let all = SETS.concat();
    let mut rng = OsRng;
    let mut out: Vec<u8> = SETS
        .iter()
        .filter_map(|set| set.choose(&mut rng))
        .copied()
        .collect();
    while out.len() < 16 {
        out.extend(all.choose(&mut rng));
    }
    out.shuffle(&mut rng);
    String::from_utf8(out).expect("password characters are ASCII")
}

#[derive(Default, Debug, PartialEq)]
pub struct ImportSummary {
    pub added: usize,
    /// Same site and username already saved. The saved password is kept.
    pub existing: usize,
    /// Rows without a web address or password (apps, notes, cards).
    pub skipped: usize,
}

/// Imports a password CSV exported by Chrome, Edge, Firefox, Bitwarden, Safari or 1Password.
/// Columns are found by header name, and logins that are already saved are never overwritten.
pub fn import_csv(conn: &Connection, key: &[u8; 32], text: &str) -> Result<ImportSummary> {
    let mut rows = parse_csv(text.trim_start_matches('\u{feff}')).into_iter();
    let header: Vec<String> = rows
        .next()
        .unwrap_or_default()
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    let column = |names: &[&str]| header.iter().position(|h| names.contains(&h.as_str()));
    let (Some(url_col), Some(pass_col)) = (
        column(&["url", "login_uri", "website", "uri", "web site"]),
        column(&["password", "login_password"]),
    ) else {
        anyhow::bail!(
            "This CSV has no URL and password columns. Export it again as a password CSV."
        );
    };
    let user_col = column(&["username", "login_username", "user", "email", "login"]);

    let tx = conn.unchecked_transaction()?;
    let mut summary = ImportSummary::default();
    for row in rows {
        let cell = |col: usize| row.get(col).map(|v| v.trim()).unwrap_or("");
        let password = row.get(pass_col).map(String::as_str).unwrap_or("");
        let username = user_col.map(cell).unwrap_or("");
        let Some(origin) = import_origin(cell(url_col)).filter(|_| !password.is_empty()) else {
            if row.iter().any(|v| !v.trim().is_empty()) {
                summary.skipped += 1;
            }
            continue;
        };
        if exists(&tx, &origin, username)? {
            summary.existing += 1;
        } else {
            save(&tx, key, &origin, username, password)?;
            summary.added += 1;
        }
    }
    tx.commit()?;
    Ok(summary)
}

/// Exports sometimes store a bare host ("example.com"); treat it as https.
fn import_origin(url: &str) -> Option<String> {
    page_origin(url).or_else(|| {
        (!url.is_empty() && !url.contains("://")).then(|| page_origin(&format!("https://{url}")))?
    })
}

/// RFC 4180 CSV: quoted fields may hold commas, line breaks and doubled quotes.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

pub fn get(conn: &Connection, key: &[u8; 32], id: &str) -> Result<Option<Credential>> {
    let mut stmt = conn.prepare(
        "SELECT id, origin, username, password, updated_at, last_used FROM credentials WHERE id = ?1",
    )?;
    let rows = stmt.query_map(params![id], row_to_enc)?;
    Ok(decrypt_rows(key, rows)?.into_iter().next())
}

pub fn save(
    conn: &Connection,
    key: &[u8; 32],
    origin: &str,
    username: &str,
    password: &str,
) -> Result<()> {
    // Later than any change another device made, even if that device's clock runs ahead.
    let last: i64 = conn.query_row(
        "SELECT MAX(IFNULL((SELECT updated_at FROM credentials WHERE origin = ?1 AND username = ?2), 0),
                    IFNULL((SELECT deleted_at FROM password_deletions WHERE origin = ?1 AND username = ?2), 0))",
        params![origin, username],
        |row| row.get(0),
    )?;
    put(conn, key, origin, username, password, now().max(last + 1))
}

/// Saves a login that was last changed at `at`.
pub fn put(
    conn: &Connection,
    key: &[u8; 32],
    origin: &str,
    username: &str,
    password: &str,
    at: i64,
) -> Result<()> {
    let enc = crypto::encrypt_text(key, password)?;
    let id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO credentials (id, origin, username, password, created_at, updated_at, last_used) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 0)
         ON CONFLICT(origin, username) DO UPDATE SET password = ?4, updated_at = ?5",
        params![id, origin, username, enc, at],
    )?;
    conn.execute(
        "DELETE FROM password_deletions WHERE origin = ?1 AND username = ?2",
        params![origin, username],
    )?;
    Ok(())
}

pub fn stored_password(
    conn: &Connection,
    key: &[u8; 32],
    origin: &str,
    username: &str,
) -> Result<Option<String>> {
    let enc: Option<String> = conn
        .query_row(
            "SELECT password FROM credentials WHERE origin = ?1 AND username = ?2",
            params![origin, username],
            |row| row.get(0),
        )
        .optional()?;
    match enc {
        Some(e) => Ok(Some(crypto::decrypt_text(key, &e)?)),
        None => Ok(None),
    }
}

pub fn for_origin(conn: &Connection, key: &[u8; 32], origin: &str) -> Result<Vec<Credential>> {
    let mut stmt = conn.prepare(
        "SELECT id, origin, username, password, updated_at, last_used FROM credentials WHERE origin = ?1 ORDER BY last_used DESC, updated_at DESC",
    )?;
    let rows = stmt.query_map(params![origin], row_to_enc)?;
    decrypt_rows(key, rows)
}

pub fn exists(conn: &Connection, origin: &str, username: &str) -> Result<bool> {
    let mut stmt = conn
        .prepare_cached("SELECT 1 FROM credentials WHERE origin = ?1 AND username = ?2 LIMIT 1")?;
    Ok(stmt.exists(params![origin, username])?)
}

pub fn list_metadata(conn: &Connection) -> Result<Vec<CredentialSummary>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, origin, username FROM credentials ORDER BY origin ASC, username ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(CredentialSummary {
            id: row.get(0)?,
            origin: row.get(1)?,
            username: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn list(conn: &Connection, key: &[u8; 32]) -> Result<Vec<Credential>> {
    let mut stmt = conn.prepare(
        "SELECT id, origin, username, password, updated_at, last_used FROM credentials ORDER BY origin ASC, username ASC",
    )?;
    let rows = stmt.query_map([], row_to_enc)?;
    decrypt_rows(key, rows)
}

pub fn delete(conn: &Connection, id: &str) -> Result<()> {
    let gone: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT origin, username, updated_at FROM credentials WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((origin, username, updated_at)) = gone.filter(|_| password_vault::is_kept(conn)) {
        password_vault::note_deleted(conn, &origin, &username, now().max(updated_at + 1))?;
    }
    conn.execute("DELETE FROM credentials WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn touch(conn: &Connection, origin: &str, username: &str) -> Result<()> {
    conn.execute(
        "UPDATE credentials SET last_used = ?1 WHERE origin = ?2 AND username = ?3",
        params![now(), origin, username],
    )?;
    Ok(())
}

fn row_to_enc(row: &rusqlite::Row) -> rusqlite::Result<Credential> {
    Ok(Credential {
        id: row.get(0)?,
        origin: row.get(1)?,
        username: row.get(2)?,
        password: row.get(3)?,
        updated_at: row.get(4)?,
        last_used: row.get(5)?,
    })
}

fn decrypt_rows<I>(key: &[u8; 32], rows: I) -> Result<Vec<Credential>>
where
    I: Iterator<Item = rusqlite::Result<Credential>>,
{
    let mut out = Vec::new();
    for row in rows {
        let mut cred = row?;
        cred.password = crypto::decrypt_text(key, &cred.password).unwrap_or_default();
        out.push(cred);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> (Connection, [u8; 32]) {
        let conn = crate::storage::database::in_memory().unwrap();
        crate::storage::migrations::run(&conn).unwrap();
        (conn, crypto::random_key())
    }

    #[test]
    fn generated_passwords_are_strong_and_unique() {
        let a = generate();
        assert_eq!(a.len(), 16);
        assert!(a.chars().any(|c| c.is_ascii_lowercase()));
        assert!(a.chars().any(|c| c.is_ascii_uppercase()));
        assert!(a.chars().any(|c| c.is_ascii_digit()));
        assert!(a.chars().any(|c| "-_.:!".contains(c)));
        assert!(!a.chars().any(|c| "0Oo1lI".contains(c)));
        assert_ne!(a, generate());
    }

    #[test]
    fn csv_parser_handles_quotes_commas_and_line_breaks() {
        let rows = parse_csv("a,\"b,c\",\"say \"\"hi\"\"\"\r\n\"line\nbreak\",,x\n");
        assert_eq!(rows[0], ["a", "b,c", "say \"hi\""]);
        assert_eq!(rows[1], ["line\nbreak", "", "x"]);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn imports_chrome_bitwarden_and_firefox_exports() {
        let (conn, key) = test_db();
        let chrome = "\u{feff}name,url,username,password,note\n\
            example.com,https://example.com/login,alice,p1,\n\
            app,android://xyz@com.app,bob,p2,\n";
        let got = import_csv(&conn, &key, chrome).unwrap();
        assert_eq!(
            got,
            ImportSummary {
                added: 1,
                existing: 0,
                skipped: 1
            }
        );

        let bitwarden = "folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n\
            ,,login,Shop,,,0,shop.test,carol,\"p,3\",\n\
            ,,note,Secret note,hi,,0,,,,\n";
        let got = import_csv(&conn, &key, bitwarden).unwrap();
        assert_eq!(
            got,
            ImportSummary {
                added: 1,
                existing: 0,
                skipped: 1
            }
        );
        assert_eq!(
            stored_password(&conn, &key, "https://shop.test", "carol")
                .unwrap()
                .as_deref(),
            Some("p,3")
        );

        // A newer export must not overwrite a password that is already saved.
        let firefox = "\"url\",\"username\",\"password\",\"httpRealm\"\n\
            \"https://example.com\",\"alice\",\"old\",\"\"\n";
        let got = import_csv(&conn, &key, firefox).unwrap();
        assert_eq!(
            got,
            ImportSummary {
                added: 0,
                existing: 1,
                skipped: 0
            }
        );
        assert_eq!(
            stored_password(&conn, &key, "https://example.com", "alice")
                .unwrap()
                .as_deref(),
            Some("p1")
        );
    }

    #[test]
    fn rejects_csv_without_password_columns() {
        let (conn, key) = test_db();
        assert!(import_csv(&conn, &key, "title,notes\na,b\n").is_err());
    }

    #[test]
    fn origin_comes_from_the_real_page_url() {
        assert_eq!(
            page_origin("https://accounts.example.com/login?next=/#x").as_deref(),
            Some("https://accounts.example.com")
        );
        assert_eq!(
            page_origin("http://localhost:3000/a").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            page_origin("https://example.com:443/").as_deref(),
            Some("https://example.com")
        );
        for url in [
            "about:blank",
            "data:text/html,x",
            "file:///C:/a.html",
            "neura://newtab",
            "",
        ] {
            assert_eq!(page_origin(url), None, "{url}");
        }
    }
}
