use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use serde_json::Value;
use std::path::Path;

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const PREFIX: &str = "v1:";

pub fn random_key() -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    OsRng.fill_bytes(&mut key);
    key
}

pub fn store_key(data_dir: &Path) -> Result<[u8; KEY_LEN]> {
    let path = data_dir.join("Local State.json");
    let mut state =
        crate::utils::platform::read_json(&path)?.unwrap_or_else(|| serde_json::json!({}));
    if let Some(text) = state
        .get("os_crypt")
        .and_then(|v| v.get("encrypted_key"))
        .and_then(|v| v.as_str())
    {
        let protected = STANDARD.decode(text)?;
        let key = unprotect(&protected)?;
        if key.len() == KEY_LEN {
            let mut out = [0u8; KEY_LEN];
            out.copy_from_slice(&key);
            return Ok(out);
        }
    }
    let key = random_key();
    let protected = protect(&key)?;
    let root = object_child(&mut state, "os_crypt");
    root.insert(
        "encrypted_key".into(),
        Value::String(STANDARD.encode(protected)),
    );
    crate::utils::platform::write_json_atomic(&path, &state)?;
    Ok(key)
}

/// Encrypts with AES-256-GCM: a fresh nonce, then the ciphertext. `label` says what the data is, so
/// that one sealed value can't be passed off as another.
pub fn seal(key: &[u8; KEY_LEN], data: &[u8], label: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("bad key"))?;
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: data,
                aad: label,
            },
        )
        .map_err(|_| anyhow!("encrypt failed"))?;
    Ok([&nonce[..], &sealed].concat())
}

pub fn unseal(key: &[u8; KEY_LEN], sealed: &[u8], label: &[u8]) -> Result<Vec<u8>> {
    anyhow::ensure!(sealed.len() > NONCE_LEN, "bad encrypted value");
    let (nonce, body) = sealed.split_at(NONCE_LEN);
    Aes256Gcm::new_from_slice(key)
        .map_err(|_| anyhow!("bad key"))?
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: body,
                aad: label,
            },
        )
        .map_err(|_| anyhow!("decrypt failed"))
}

pub fn encrypt_text(key: &[u8; KEY_LEN], text: &str) -> Result<String> {
    let sealed = seal(key, text.as_bytes(), b"")?;
    Ok(format!("{PREFIX}{}", STANDARD.encode(sealed)))
}

pub fn decrypt_text(key: &[u8; KEY_LEN], text: &str) -> Result<String> {
    let Some(encoded) = text.strip_prefix(PREFIX) else {
        return Ok(text.to_string());
    };
    let plain = unseal(key, &STANDARD.decode(encoded)?, b"")?;
    Ok(String::from_utf8(plain)?)
}

fn object_child<'a>(value: &'a mut Value, key: &str) -> &'a mut serde_json::Map<String, Value> {
    if !value.is_object() {
        *value = serde_json::json!({});
    }
    let root = value.as_object_mut().expect("JSON value is an object");
    let child = root
        .entry(key.to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !child.is_object() {
        *child = serde_json::json!({});
    }
    child.as_object_mut().expect("JSON child is an object")
}

// Account credentials must never use the unprotected non-Windows fallback.
pub fn protect_local(data: &[u8]) -> Result<Vec<u8>> {
    anyhow::ensure!(cfg!(windows), "Protected account storage requires Windows.");
    protect(data)
}

pub fn unprotect_local(data: &[u8]) -> Result<Vec<u8>> {
    anyhow::ensure!(cfg!(windows), "Protected account storage requires Windows.");
    unprotect(data)
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            windows::core::PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )?;
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as _));
        Ok(bytes)
    }
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{
            CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )?;
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as _));
        Ok(bytes)
    }
}

#[cfg(not(windows))]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}

#[cfg(not(windows))]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}
