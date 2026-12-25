//! Saved passwords, kept in step between devices without the account's database being able to read
//! them. docs/SYNC.md describes the format, which Ventus Mobile shares (PasswordVault.kt).
//!
//! A random key locks the list of passwords. A passphrase that never leaves the device locks that
//! key. This device keeps the key under Windows data protection, so the passphrase is asked once.
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::num::NonZeroU32;

use super::{crypto, passwords, settings_store};

const VERSION: u32 = 1;
const ROUNDS: u32 = 600_000;
/// Nobody can make this device try fewer rounds, or keep it busy for minutes.
const USABLE_ROUNDS: std::ops::RangeInclusive<u32> = ROUNDS..=5_000_000;
pub const SHORTEST_PASSPHRASE: usize = 12;
/// A record holds at most 1 MiB, and encoding makes the list a third longer.
const LARGEST_LIST: usize = 500_000;
/// About what JSON adds to each login.
const ROW: usize = 64;
/// Hides how long the list is.
const BLOCK: usize = 4096;
const MOST_DELETIONS: usize = 2000;
const VAULT_KEY: &str = "password_vault";
/// The account and the vault whose removal may not have reached it yet.
const REMOVED_KEY: &str = "password_vault_removed";

/// What the account holds: `{id, off: true}` once password sync was removed, or everything else.
#[derive(Serialize, Deserialize, Default)]
struct Sealed {
    v: u32,
    id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    salt: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    rounds: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    list: String,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The opened vault, as this device keeps it.
#[derive(Serialize, Deserialize, Clone)]
pub struct Vault {
    uid: String,
    pub id: String,
    salt: String,
    rounds: u32,
    wrapped: String,
    key: String,
    /// The vault that this one was made to replace, when its passphrase was forgotten or changed.
    #[serde(default)]
    over: Option<String>,
    /// Its key, when this device knew it. Changes that only it holds move to this vault.
    #[serde(default)]
    over_key: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Login {
    site: String,
    user: String,
    pass: String,
    at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Gone {
    site: String,
    user: String,
    at: i64,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
struct List {
    #[serde(default)]
    items: Vec<Login>,
    #[serde(default)]
    deleted: Vec<Gone>,
}

impl List {
    /// The newest change of each login wins, a deletion included.
    fn merge(self, other: List) -> List {
        let mut newest: BTreeMap<(String, String), (i64, Option<String>)> = BTreeMap::new();
        let items = self.items.into_iter().chain(other.items);
        let deleted = self.deleted.into_iter().chain(other.deleted);
        let changes = items
            .map(|l| ((l.site, l.user), (l.at, Some(l.pass))))
            .chain(deleted.map(|g| ((g.site, g.user), (g.at, None))));
        for (login, change) in changes {
            // Equal times: every device has to choose the same one.
            let entry = newest.entry(login).or_insert_with(|| change.clone());
            if change > *entry {
                *entry = change;
            }
        }
        let mut list = List::default();
        for ((site, user), (at, pass)) in newest {
            match pass {
                Some(pass) => list.items.push(Login {
                    site,
                    user,
                    pass,
                    at,
                }),
                None => list.deleted.push(Gone { site, user, at }),
            }
        }
        list.deleted.sort_by_key(|gone| -gone.at);
        list.deleted.truncate(MOST_DELETIONS);
        list.deleted
            .sort_by(|a, b| (&a.site, &a.user).cmp(&(&b.site, &b.user)));
        list
    }

    /// Without the oldest logins of a list too long to save. Every device has to leave out the same
    /// ones, so it goes by the text itself and not by how JSON writes it.
    fn fitting(mut self) -> List {
        let size = |list: &List| -> usize {
            let items = list.items.iter();
            let items = items.map(|l| l.site.len() + l.user.len() + l.pass.len() + ROW);
            let deleted = list.deleted.iter();
            let deleted = deleted.map(|gone| gone.site.len() + gone.user.len() + ROW);
            items.chain(deleted).sum()
        };
        self.items.sort_by_key(|login| -login.at);
        while size(&self) > LARGEST_LIST && !self.items.is_empty() {
            self.items.truncate(self.items.len() * 9 / 10);
        }
        self.merge(List::default())
    }

    /// Padded with spaces, which JSON allows.
    fn json(&self) -> Result<String> {
        let mut json = serde_json::to_string(self)?;
        json.push_str(&" ".repeat(json.len().next_multiple_of(BLOCK) - json.len()));
        Ok(json)
    }
}

/// How the account's vault relates to this device's.
enum Cloud {
    /// Nothing is there, or only what this vault replaces.
    Free,
    Mine(Sealed),
    /// Removed on another device, or locked with a passphrase that this device does not know.
    Other,
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn label(uid: &str, id: &str, part: &str) -> Vec<u8> {
    format!("ventus-passwords/{VERSION}/{uid}/{id}/{part}").into_bytes()
}

fn key_from(passphrase: &str, salt: &[u8], rounds: u32) -> Result<[u8; 32]> {
    ensure!(USABLE_ROUNDS.contains(&rounds), "unusable vault");
    let mut key = [0; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(rounds).unwrap_or(NonZeroU32::MIN),
        salt,
        passphrase.trim().as_bytes(),
        &mut key,
    );
    Ok(key)
}

fn key_in(text: &str) -> Result<[u8; 32]> {
    let bytes = STANDARD.decode(text)?;
    bytes.try_into().map_err(|_| anyhow::anyhow!("bad key"))
}

/// A vault that is really there and that this version can read.
fn sealed_in(cloud: &str) -> Option<Sealed> {
    let sealed: Sealed = serde_json::from_str(cloud).ok()?;
    (sealed.v == VERSION && !sealed.id.is_empty() && !sealed.off).then_some(sealed)
}

impl Vault {
    pub fn create(uid: &str, passphrase: &str, over: Option<String>) -> Result<Self> {
        let long_enough = passphrase.trim().chars().count() >= SHORTEST_PASSPHRASE;
        ensure!(long_enough, "short passphrase");
        let (salt, key) = (random::<16>(), random::<32>());
        let id = uuid::Uuid::new_v4().to_string();
        let lock = key_from(passphrase, &salt, ROUNDS)?;
        Ok(Self {
            uid: uid.into(),
            salt: STANDARD.encode(salt),
            rounds: ROUNDS,
            wrapped: STANDARD.encode(crypto::seal(&lock, &key, &label(uid, &id, "key"))?),
            key: STANDARD.encode(key),
            id,
            over,
            over_key: None,
        })
    }

    /// `old` is the vault this device used until now.
    pub fn replacing(mut self, old: &Vault) -> Self {
        self.over_key = if self.over.as_ref() == Some(&old.id) {
            Some(old.key.clone())
        } else {
            // Changed twice before the first change went up.
            let same = self.over.is_some() && self.over == old.over;
            old.over_key.clone().filter(|_| same)
        };
        self
    }

    /// None: the passphrase is wrong.
    pub fn unlock(uid: &str, passphrase: &str, cloud: &str) -> Result<Option<Self>> {
        let Some(sealed) = sealed_in(cloud) else {
            anyhow::bail!("no vault to unlock");
        };
        let lock = key_from(passphrase, &STANDARD.decode(&sealed.salt)?, sealed.rounds)?;
        let wrapped = STANDARD.decode(&sealed.key)?;
        let Ok(key) = crypto::unseal(&lock, &wrapped, &label(uid, &sealed.id, "key")) else {
            return Ok(None);
        };
        ensure!(key.len() == 32, "bad key");
        Ok(Some(Self {
            uid: uid.into(),
            id: sealed.id,
            salt: sealed.salt,
            rounds: sealed.rounds,
            wrapped: sealed.key,
            key: STANDARD.encode(key),
            over: None,
            over_key: None,
        }))
    }

    fn look(&self, cloud: &str) -> Cloud {
        if cloud.is_empty() {
            return Cloud::Free;
        }
        let Ok(sealed) = serde_json::from_str::<Sealed>(cloud) else {
            return Cloud::Other;
        };
        match (sealed.id == self.id, sealed.off) {
            (true, true) => Cloud::Other,
            (false, true) => Cloud::Free,
            (true, false) if sealed.v == VERSION => Cloud::Mine(sealed),
            _ if self.over.as_ref() == Some(&sealed.id) => Cloud::Free,
            _ => Cloud::Other,
        }
    }

    fn open(&self, sealed: &Sealed) -> Result<List> {
        let key = if sealed.id == self.id {
            Some(&self.key)
        } else {
            self.over_key
                .as_ref()
                .filter(|_| self.over.as_ref() == Some(&sealed.id))
        };
        let key = key_in(key.ok_or_else(|| anyhow::anyhow!("another vault"))?)?;
        let list = STANDARD.decode(&sealed.list)?;
        let list = crypto::unseal(&key, &list, &label(&self.uid, &sealed.id, "list"))?;
        Ok(serde_json::from_slice(&list)?)
    }

    fn seal(&self, list: &List) -> Result<String> {
        let label = label(&self.uid, &self.id, "list");
        let list = crypto::seal(&key_in(&self.key)?, list.json()?.as_bytes(), &label)?;
        Ok(serde_json::to_string(&Sealed {
            v: VERSION,
            id: self.id.clone(),
            off: false,
            salt: self.salt.clone(),
            rounds: self.rounds,
            key: self.wrapped.clone(),
            list: STANDARD.encode(list),
        })?)
    }

    fn kept(conn: &Connection) -> Option<Self> {
        let saved: String = settings_store::get(conn, VAULT_KEY).ok()??;
        let vault = crypto::unprotect_local(&STANDARD.decode(saved).ok()?).ok()?;
        serde_json::from_slice(&vault).ok()
    }

    pub fn load(conn: &Connection, uid: &str) -> Option<Self> {
        Self::kept(conn).filter(|vault| vault.uid == uid)
    }

    pub fn keep(&self, conn: &Connection) -> Result<()> {
        let vault = crypto::protect_local(&serde_json::to_vec(self)?)?;
        settings_store::set(conn, VAULT_KEY, &STANDARD.encode(vault))?;
        settings_store::delete(conn, REMOVED_KEY)
    }
}

/// Stops syncing here. The passwords stay on this device.
pub fn forget(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM password_deletions", [])?;
    settings_store::delete(conn, REMOVED_KEY)?;
    settings_store::delete(conn, VAULT_KEY)
}

/// Another account's key has no business here. One that can't be read right now stays.
pub fn use_account(conn: &Connection, uid: &str) -> Result<()> {
    let removed: Option<(String, String)> = settings_store::get(conn, REMOVED_KEY)?;
    let owner = Vault::kept(conn).map(|vault| vault.uid);
    let owner = owner.or(removed.map(|(owner, _)| owner));
    if owner.is_some_and(|owner| owner != uid) {
        forget(conn)?;
    }
    Ok(())
}

/// Stops syncing here and remembers to remove the passwords from the account, even if Ventus closes
/// before that worked.
pub fn remove(conn: &Connection, vault: &Vault) -> Result<()> {
    forget(conn)?;
    settings_store::set(conn, REMOVED_KEY, &(&vault.uid, &vault.id))
}

pub fn removed(conn: &Connection, uid: &str) -> Option<String> {
    let (owner, id): (String, String) = settings_store::get(conn, REMOVED_KEY).ok()??;
    (owner == uid).then_some(id)
}

pub fn is_kept(conn: &Connection) -> bool {
    matches!(settings_store::get_raw(conn, VAULT_KEY), Ok(Some(_)))
}

/// The id of the vault in the account, if there is one.
pub fn id_in(cloud: &str) -> Option<String> {
    sealed_in(cloud).map(|sealed| sealed.id)
}

#[derive(Serialize, Deserialize)]
enum Upload {
    Save { vault: Vault, list: List },
    Remove(String),
}

/// What the sync engine needs to answer the account. It holds the key, so it stays in memory.
/// None: passwords do not sync here.
pub fn upload(conn: &Connection, key: &[u8; 32], uid: &str) -> Result<Option<String>> {
    let upload = match (Vault::load(conn, uid), removed(conn, uid)) {
        (Some(vault), _) => Upload::Save {
            vault,
            list: load_list(conn, key)?,
        },
        (None, Some(id)) => Upload::Remove(id),
        (None, None) => return Ok(None),
    };
    Ok(Some(serde_json::to_string(&upload)?))
}

/// None: nothing to save.
pub fn merge(local: &str, cloud: &str) -> Option<String> {
    let (vault, list) = match serde_json::from_str(local).ok()? {
        Upload::Save { vault, list } => (vault, list),
        Upload::Remove(id) => {
            let off = Sealed {
                v: VERSION,
                off: true,
                id: id_in(cloud).filter(|there| *there == id)?,
                ..Default::default()
            };
            return serde_json::to_string(&off).ok();
        }
    };
    match vault.look(cloud) {
        Cloud::Mine(sealed) => {
            // A list that can't be read is never replaced.
            let theirs = vault.open(&sealed).ok()?.merge(List::default());
            let merged = list.merge(theirs.clone()).fitting();
            (merged != theirs).then(|| vault.seal(&merged).ok())?
        }
        Cloud::Free => {
            let replaced = sealed_in(cloud).and_then(|sealed| vault.open(&sealed).ok());
            let list = list.merge(replaced.unwrap_or_default()).fitting();
            vault.seal(&list).ok()
        }
        Cloud::Other => None,
    }
}

/// Takes in what another device saved. False: this device's vault is no longer the account's.
pub fn apply(conn: &Connection, key: &[u8; 32], vault: &Vault, cloud: &str) -> Result<bool> {
    let theirs = match vault.look(cloud) {
        Cloud::Free => return Ok(true),
        Cloud::Mine(sealed) => vault.open(&sealed)?,
        Cloud::Other => return Ok(false),
    };
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let here = load_list(&tx, key)?;
    let merged = here.clone().merge(theirs);
    for login in merged
        .items
        .iter()
        .filter(|login| !here.items.contains(login))
    {
        // Fill asks for the origin exactly as a page reports it.
        if passwords::page_origin(&login.site).as_ref() == Some(&login.site) {
            passwords::put(&tx, key, &login.site, &login.user, &login.pass, login.at)?;
        }
    }
    for gone in merged
        .deleted
        .iter()
        .filter(|gone| !here.deleted.contains(gone))
    {
        tx.execute(
            "DELETE FROM credentials WHERE origin = ?1 AND username = ?2",
            params![gone.site, gone.user],
        )?;
        note_deleted(&tx, &gone.site, &gone.user, gone.at)?;
    }
    tx.commit()?;
    Ok(true)
}

pub fn note_deleted(conn: &Connection, site: &str, user: &str, at: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO password_deletions(origin, username, deleted_at) VALUES(?1, ?2, ?3)
         ON CONFLICT(origin, username) DO UPDATE SET deleted_at = ?3",
        params![site, user, at],
    )?;
    Ok(())
}

fn load_list(conn: &Connection, key: &[u8; 32]) -> Result<List> {
    let items = passwords::list(conn, key)?
        .into_iter()
        // One that cannot be decrypted here comes back empty.
        .filter(|login| !login.password.is_empty())
        .map(|login| Login {
            site: login.origin,
            user: login.username,
            pass: login.password,
            at: login.updated_at,
        })
        .collect();
    let deleted = conn
        .prepare("SELECT origin, username, deleted_at FROM password_deletions")?
        .query_map([], |row| {
            Ok(Gone {
                site: row.get(0)?,
                user: row.get(1)?,
                at: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(List { items, deleted })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSPHRASE: &str = "correct horse battery";

    fn device() -> (Connection, [u8; 32]) {
        let conn = crate::storage::database::in_memory().unwrap();
        crate::storage::migrations::run(&conn).unwrap();
        (conn, crypto::random_key())
    }

    fn sent(conn: &Connection, key: &[u8; 32], vault: &Vault) -> String {
        vault.keep(conn).unwrap();
        upload(conn, key, "me").unwrap().unwrap()
    }

    fn logins(conn: &Connection, key: &[u8; 32]) -> Vec<(String, String)> {
        let all = passwords::list(conn, key).unwrap();
        all.into_iter().map(|l| (l.username, l.password)).collect()
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    #[test]
    fn passwords_travel_and_the_database_cannot_read_them() {
        let ((a, a_key), (b, b_key)) = (device(), device());
        let site = "https://bank.test";
        passwords::save(&a, &a_key, site, "ann", "s3cret-pass").unwrap();
        passwords::save(&a, &a_key, site, "old", "gone-soon").unwrap();
        let vault = Vault::create("me", PASSPHRASE, None).unwrap();
        vault.keep(&a).unwrap();
        let cloud = merge(&sent(&a, &a_key, &vault), "").unwrap();
        for secret in ["bank.test", "s3cret-pass", PASSPHRASE, vault.key.as_str()] {
            assert!(!cloud.contains(secret), "{secret} can be read");
        }

        assert!(Vault::unlock("me", "wrong passphrase", &cloud)
            .unwrap()
            .is_none());
        assert!(Vault::unlock("someone else", PASSPHRASE, &cloud)
            .unwrap()
            .is_none());
        let phone = Vault::unlock("me", &format!(" {PASSPHRASE} "), &cloud)
            .unwrap()
            .unwrap();
        phone.keep(&b).unwrap();
        assert!(apply(&b, &b_key, &phone, &cloud).unwrap());
        assert_eq!(
            logins(&b, &b_key),
            [pair("ann", "s3cret-pass"), pair("old", "gone-soon")]
        );
        assert!(merge(&sent(&b, &b_key, &phone), &cloud).is_none());

        // A change there and a deletion here both arrive, whichever goes up first.
        passwords::save(&b, &b_key, site, "ann", "new-pass").unwrap();
        let id = passwords::list(&a, &a_key)
            .unwrap()
            .into_iter()
            .find(|l| l.username == "old");
        passwords::delete(&a, &id.unwrap().id).unwrap();
        let cloud = merge(&sent(&a, &a_key, &vault), &cloud).unwrap();
        let cloud = merge(&sent(&b, &b_key, &phone), &cloud).unwrap();
        for (conn, key, vault) in [(&a, &a_key, &vault), (&b, &b_key, &phone)] {
            assert!(apply(conn, key, vault, &cloud).unwrap());
            assert_eq!(logins(conn, key), [pair("ann", "new-pass")]);
        }
        // Saved again after it was deleted: it is back.
        passwords::save(&a, &a_key, site, "old", "again").unwrap();
        let cloud = merge(&sent(&a, &a_key, &vault), &cloud).unwrap();
        apply(&b, &b_key, &phone, &cloud).unwrap();
        assert_eq!(
            logins(&b, &b_key),
            [pair("ann", "new-pass"), pair("old", "again")]
        );
    }

    #[test]
    fn a_new_passphrase_locks_the_other_devices_out_until_they_have_it() {
        let ((a, a_key), (b, b_key)) = (device(), device());
        passwords::save(&a, &a_key, "https://a.test", "ann", "one").unwrap();
        let old = Vault::create("me", PASSPHRASE, None).unwrap();
        let first = merge(&sent(&a, &a_key, &old), "").unwrap();

        // Not knowing that there is one already never replaces it.
        let blind = Vault::create("me", PASSPHRASE, None).unwrap();
        assert!(merge(&sent(&b, &b_key, &blind), &first).is_none());
        assert!(!apply(&b, &b_key, &blind, &first).unwrap());

        let new = Vault::create("me", "another passphrase", id_in(&first)).unwrap();
        assert!(apply(&a, &a_key, &new, &first).unwrap());
        let second = merge(&sent(&a, &a_key, &new), &first).unwrap();
        assert!(!apply(&b, &b_key, &old, &second).unwrap());
        assert!(merge(&sent(&b, &b_key, &old), &second).is_none());
        assert!(Vault::unlock("me", PASSPHRASE, &second).unwrap().is_none());

        // Removed from the account: nothing is left to read, and a new start is possible.
        remove(&a, &new).unwrap();
        use_account(&a, "me").unwrap();
        let removal = upload(&a, &a_key, "me").unwrap().unwrap();
        assert!(merge(&removal, &first).is_none(), "only its own vault");
        let removed = merge(&removal, &second).unwrap();
        assert!(removed.len() < 100 && id_in(&removed).is_none());
        assert!(!apply(&a, &a_key, &new, &removed).unwrap());
        assert!(merge(&sent(&a, &a_key, &new), &removed).is_none());
        assert!(merge(&sent(&a, &a_key, &blind), &removed).is_some());
        assert_eq!(logins(&a, &a_key), [pair("ann", "one")]);
    }

    #[test]
    fn a_new_passphrase_keeps_what_another_device_just_saved() {
        let ((a, a_key), (b, b_key)) = (device(), device());
        passwords::save(&a, &a_key, "https://a.test", "ann", "one").unwrap();
        let old = Vault::create("me", PASSPHRASE, None).unwrap();
        let first = merge(&sent(&a, &a_key, &old), "").unwrap();
        passwords::save(&b, &b_key, "https://b.test", "bob", "two").unwrap();
        let newer = merge(&sent(&b, &b_key, &old), &first).unwrap();

        // Twice in a row, before the first change went up.
        let new = Vault::create("me", "another passphrase", id_in(&first)).unwrap();
        let new = new.replacing(&old);
        let newest = Vault::create("me", "the third passphrase", id_in(&first)).unwrap();
        let newest = newest.replacing(&new);
        let cloud = merge(&sent(&a, &a_key, &newest), &newer).unwrap();
        assert!(apply(&a, &a_key, &newest, &cloud).unwrap());
        assert_eq!(logins(&a, &a_key), [pair("ann", "one"), pair("bob", "two")]);
    }

    #[test]
    fn a_weak_or_changed_vault_is_refused() {
        assert!(Vault::create("me", "  short    ", None).is_err());
        let (a, key) = device();
        passwords::save(&a, &key, "https://a.test", "ann", "one").unwrap();
        let vault = Vault::create("me", PASSPHRASE, None).unwrap();
        let cloud = merge(&sent(&a, &key, &vault), "").unwrap();
        let change = |part: &str, value: serde_json::Value| {
            let mut sealed: serde_json::Value = serde_json::from_str(&cloud).unwrap();
            sealed[part] = value;
            sealed.to_string()
        };
        assert!(Vault::unlock("me", PASSPHRASE, &change("rounds", 1000.into())).is_err());
        let mut sealed = sealed_in(&cloud).unwrap();
        let mut list = STANDARD.decode(&sealed.list).unwrap();
        assert_eq!((list.len() - 28) % BLOCK, 0, "the length tells nothing");
        list[40] ^= 1;
        sealed.list = STANDARD.encode(list);
        let unreadable = serde_json::to_string(&sealed).unwrap();
        let local = sent(&a, &key, &vault);
        assert!(merge(&local, &unreadable).is_none(), "it is left alone");
        assert!(vault.open(&sealed).is_err());
        // A newer format is left alone.
        assert!(merge(&sent(&a, &key, &vault), &change("v", 2.into())).is_none());
    }

    #[test]
    fn a_very_long_list_keeps_its_newest_logins() {
        let items = (0..9000).map(|n| Login {
            site: format!("https://site{n}.test"),
            user: "é@example.com".into(),
            pass: "a-password-of-twenty".into(),
            at: n,
        });
        let list = List {
            items: items.collect(),
            deleted: vec![],
        };
        let list = list.fitting();
        assert_eq!(list.clone().fitting(), list);
        let json = list.json().unwrap();
        assert!(
            json.len() <= LARGEST_LIST + BLOCK && json.len() % BLOCK == 0,
            "{}",
            json.len()
        );
        let kept: List = serde_json::from_str(&json).unwrap();
        assert!(kept.items.len() > 3000 && kept.items.iter().any(|l| l.at == 8999));
    }

    /// Ventus Mobile opens the same vault in PasswordVaultTest.kt.
    #[test]
    fn opens_a_vault_made_by_ventus_mobile() {
        let cloud = include_str!("fixtures/password_vault_mobile.json");
        let vault = Vault::unlock("me", "pässword for tests", cloud.trim())
            .unwrap()
            .unwrap();
        let list = vault.open(&sealed_in(cloud).unwrap()).unwrap();
        assert_eq!(list.items[0].user, "ann@example.com");
        assert_eq!(list.items[0].pass, "pass \"wörd\" \\ 1");
        assert_eq!(list.deleted[0].site, "https://old.test");
    }

    /// Prints the vault that PasswordVaultTest.kt opens.
    #[test]
    #[ignore = "only makes a test file"]
    fn makes_a_vault_for_ventus_mobile() {
        let vault = Vault::create("me", "pässword for tests", None).unwrap();
        let login = Login {
            site: "https://a.test".into(),
            user: "ann@example.com".into(),
            pass: "pass \"wörd\" \\ 1".into(),
            at: 5,
        };
        let gone = Gone {
            site: "https://old.test".into(),
            user: String::new(),
            at: 6,
        };
        println!(
            "{}",
            vault
                .seal(&List {
                    items: vec![login],
                    deleted: vec![gone]
                })
                .unwrap()
        );
    }
}
