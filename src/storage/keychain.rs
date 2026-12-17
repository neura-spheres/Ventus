use anyhow::{anyhow, Result};
use base64::{engine::general_purpose, Engine as _};
use std::{collections::BTreeMap, fs, path::PathBuf};

const SERVICE: &str = "ventus";
const FALLBACK_FILE: &str = "api_keys.local.json";

// A throwaway test profile must never reach the real account or API keys.
fn service() -> &'static str {
    if cfg!(debug_assertions) && std::env::var_os("VENTUS_DATA_DIR").is_some() {
        return "ventus-test";
    }
    SERVICE
}

pub fn set_api_key(provider: &str, key: &str) -> Result<()> {
    let provider = canonical_provider(provider);
    let keyring_result =
        keyring::Entry::new(service(), provider).and_then(|entry| entry.set_password(key));
    // The fallback file is only Base64 in the roaming profile: write it only when the keychain
    // refuses the key, and drop any older copy once the keychain holds it.
    if keyring_result.is_ok() {
        let _ = delete_fallback_api_key(provider);
        return Ok(());
    }
    if set_fallback_api_key(provider, key).is_err() {
        keyring_result?;
    }
    Ok(())
}

pub fn get_api_key(provider: &str) -> Result<Option<String>> {
    let provider = canonical_provider(provider);
    let keyring_result =
        keyring::Entry::new(service(), provider).and_then(|entry| entry.get_password());
    match keyring_result {
        Ok(key) => match non_empty_key(key) {
            Some(key) => {
                // A fallback copy is the newer key: it is only written when the keychain refused
                // an update (older builds wrote the same key to both).
                if fallback_path().exists() {
                    if let Ok(Some(newer)) = migrate_fallback_api_key(provider) {
                        return Ok(Some(newer));
                    }
                }
                Ok(Some(key))
            }
            None => migrate_fallback_api_key(provider),
        },
        Err(keyring::Error::NoEntry) => migrate_fallback_api_key(provider),
        Err(e) => match get_fallback_api_key(provider)? {
            Some(key) => Ok(Some(key)),
            None => Err(anyhow!("Keychain error: {}", e)),
        },
    }
}

pub fn delete_api_key(provider: &str) -> Result<()> {
    let provider = canonical_provider(provider);
    let _ = delete_fallback_api_key(provider);
    match keyring::Entry::new(service(), provider).and_then(|entry| entry.delete_password()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(anyhow!("Keychain error: {}", e)),
    }
}

/// Moves every key left in the fallback file into the keychain, so a provider that is never read
/// again does not keep a Base64 copy on disk.
pub fn migrate_fallback_api_keys() {
    let Ok(keys) = load_fallback_keys() else {
        return;
    };
    for provider in keys.keys() {
        let _ = get_api_key(provider);
    }
}

pub fn has_api_key(provider: &str) -> bool {
    get_api_key(provider).map(|k| k.is_some()).unwrap_or(false)
}

fn canonical_provider(provider: &str) -> &str {
    match provider {
        "openai_compatible" | "openai-compatible" | "ollama" => "openai",
        "anthropic_compatible" | "anthropic-compatible" => "anthropic",
        "gemini_compatible" | "gemini-compatible" => "gemini",
        other => other,
    }
}

fn provider_aliases(provider: &str) -> &'static [&'static str] {
    match canonical_provider(provider) {
        "openai" => &["openai", "openai_compatible", "openai-compatible", "ollama"],
        "anthropic" => &["anthropic", "anthropic_compatible", "anthropic-compatible"],
        "gemini" => &["gemini", "gemini_compatible", "gemini-compatible"],
        _ => &[],
    }
}

fn non_empty_key(key: String) -> Option<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn fallback_path() -> PathBuf {
    crate::utils::platform::data_dir().join(FALLBACK_FILE)
}

fn load_fallback_keys() -> Result<BTreeMap<String, String>> {
    let path = fallback_path();
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read_to_string(path)?;
    let map = serde_json::from_str(&raw).unwrap_or_default();
    Ok(map)
}

fn save_fallback_keys(keys: &BTreeMap<String, String>) -> Result<()> {
    let path = fallback_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_string_pretty(keys)?)?;
    Ok(())
}

fn set_fallback_api_key(provider: &str, key: &str) -> Result<()> {
    let mut keys = load_fallback_keys()?;
    keys.insert(provider.to_string(), general_purpose::STANDARD.encode(key));
    save_fallback_keys(&keys)
}

fn get_fallback_api_key(provider: &str) -> Result<Option<String>> {
    let keys = load_fallback_keys()?;
    let mut names = vec![provider];
    names.extend(provider_aliases(provider));
    for name in names {
        let Some(encoded) = keys.get(name) else {
            continue;
        };
        let decoded = general_purpose::STANDARD.decode(encoded)?;
        if let Some(key) = non_empty_key(String::from_utf8(decoded)?) {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

/// Moves a fallback key into the keychain when the keychain works again.
fn migrate_fallback_api_key(provider: &str) -> Result<Option<String>> {
    let key = get_fallback_api_key(provider)?;
    if let Some(key) = &key {
        if keyring::Entry::new(service(), provider)
            .and_then(|entry| entry.set_password(key))
            .is_ok()
        {
            let _ = delete_fallback_api_key(provider);
        }
    }
    Ok(key)
}

fn delete_fallback_api_key(provider: &str) -> Result<()> {
    let mut keys = load_fallback_keys()?;
    let before = keys.len();
    keys.remove(provider);
    for alias in provider_aliases(provider) {
        keys.remove(*alias);
    }
    if keys.is_empty() {
        let path = fallback_path();
        return match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    if keys.len() == before {
        return Ok(());
    }
    save_fallback_keys(&keys)
}
