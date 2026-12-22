use std::path::Path;

use wry::WebView;

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use webview2_com::{
        BrowserExtensionEnableCompletedHandler, BrowserExtensionRemoveCompletedHandler,
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2, ICoreWebView2BrowserExtension, ICoreWebView2BrowserExtensionList,
            ICoreWebView2Profile7, ICoreWebView2_13,
        },
        ProfileAddBrowserExtensionCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler,
    };
    use wry::WebViewExtWindows;
    use wv2core::{Interface, PCWSTR, PWSTR};
    use wv2win::Win32::Foundation::BOOL as WV2BOOL;

    type Done = Arc<Mutex<Option<Box<dyn FnOnce(Option<String>) + Send + 'static>>>>;

    fn done_box(done: Box<dyn FnOnce(Option<String>) + Send + 'static>) -> Done {
        Arc::new(Mutex::new(Some(done)))
    }

    fn finish(done: &Done, id: Option<String>) {
        if let Ok(mut done) = done.lock() {
            if let Some(done) = done.take() {
                done(id);
            }
        }
    }

    fn to_wide(s: &str) -> (PCWSTR, Vec<u16>) {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        (PCWSTR(v.as_ptr()), v)
    }

    unsafe fn pwstr_to_string(ptr: PWSTR) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let s = ptr.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr.0 as *const _));
        s
    }

    fn profile(wv: &WebView) -> Option<ICoreWebView2Profile7> {
        let controller = wv.controller();
        let webview: ICoreWebView2 = unsafe { controller.CoreWebView2().ok()? };
        let webview13: ICoreWebView2_13 = webview.cast().ok()?;
        let profile = unsafe { webview13.Profile().ok()? };
        profile.cast().ok()
    }

    fn ext_name(ext: &ICoreWebView2BrowserExtension) -> String {
        unsafe {
            let mut p = PWSTR::null();
            let _ = ext.Name(&mut p);
            pwstr_to_string(p)
        }
    }

    fn ext_id(ext: &ICoreWebView2BrowserExtension) -> String {
        unsafe {
            let mut p = PWSTR::null();
            let _ = ext.Id(&mut p);
            pwstr_to_string(p)
        }
    }

    fn is_ubol(ext: &ICoreWebView2BrowserExtension) -> bool {
        let name = ext_name(ext).to_ascii_lowercase();
        name.contains("ubo lite") || name.contains("ublock origin lite")
    }

    fn ubol_copies(list: &ICoreWebView2BrowserExtensionList) -> Vec<ICoreWebView2BrowserExtension> {
        let mut count = 0;
        unsafe {
            let _ = list.Count(&mut count);
        }
        (0..count)
            .filter_map(|i| unsafe { list.GetValueAtIndex(i) }.ok())
            .filter(is_ubol)
            .collect()
    }

    fn set_enabled(ext: ICoreWebView2BrowserExtension, enabled: bool, done: Done) {
        let id = ext_id(&ext);
        let mut current = WV2BOOL(0);
        if unsafe { ext.IsEnabled(&mut current) }.is_ok() && current.as_bool() == enabled {
            tracing::info!(target: "ventus::ubol", enabled, "ubol: extension already in requested state");
            finish(&done, Some(id));
            return;
        }
        let done_cb = done.clone();
        let handler = BrowserExtensionEnableCompletedHandler::create(Box::new(move |err| {
            if let Err(e) = err {
                tracing::warn!("ubol: enable failed: {}", e);
                finish(&done_cb, None);
            } else {
                tracing::info!(target: "ventus::ubol", enabled, "ubol: enable completed");
                finish(&done_cb, Some(id.clone()));
            }
            Ok(())
        }));
        unsafe {
            if let Err(e) = ext.Enable(enabled, &handler) {
                tracing::warn!("ubol: enable request failed: {}", e);
                finish(&done, None);
            }
        }
    }

    /// An unpacked extension without a manifest `"key"` derives its ID from its path, so older
    /// Ventus builds (or a fallback to the program folder) could leave a second uBOL copy
    /// registered beside the active one. Its blocks win over our allow rules and site exceptions,
    /// and turning the blocker off only reaches one copy, so drop every copy but `keep`, then run
    /// `then`.
    fn remove_copies(list: &ICoreWebView2BrowserExtensionList, keep: &str, then: Then) {
        let stale = ubol_copies(list)
            .into_iter()
            .filter(|ext| ext_id(ext) != keep)
            .collect();
        remove_each(stale, then);
    }

    type Then = Box<dyn FnOnce()>;

    // If removing a stale duplicate fails, disable it before moving on so it cannot stay
    // active in the background and override our allow rules or site exceptions.
    fn disable_stale(
        ext: ICoreWebView2BrowserExtension,
        id: String,
        stale: Vec<ICoreWebView2BrowserExtension>,
        then: Then,
    ) {
        let mut current = WV2BOOL(0);
        if unsafe { ext.IsEnabled(&mut current) }.is_ok() && !current.as_bool() {
            tracing::info!(target: "ventus::ubol", %id, "ubol: stale duplicate already disabled");
            remove_each(stale, then);
            return;
        }
        let next = Rc::new(RefCell::new(Some((stale, then))));
        let next_cb = next.clone();
        let id_cb = id.clone();
        let disabled = BrowserExtensionEnableCompletedHandler::create(Box::new(move |err| {
            if let Err(e) = err {
                tracing::warn!(
                    target: "ventus::ubol",
                    id = %id_cb,
                    "ubol: stale duplicate disable fallback failed: {}",
                    e
                );
            } else {
                tracing::info!(
                    target: "ventus::ubol",
                    id = %id_cb,
                    "ubol: disabled stale duplicate after remove failure"
                );
            }
            if let Some((stale, then)) = next_cb.borrow_mut().take() {
                remove_each(stale, then);
            }
            Ok(())
        }));
        if let Err(e) = unsafe { ext.Enable(false, &disabled) } {
            tracing::warn!(
                target: "ventus::ubol",
                %id,
                "ubol: stale duplicate disable fallback request failed: {}",
                e
            );
            if let Some((stale, then)) = next.borrow_mut().take() {
                remove_each(stale, then);
            }
        }
    }

    // One at a time, and `then` only after the last: removing while uBOL reloads made its
    // readiness page fail to open (0x80070057).
    fn remove_each(mut stale: Vec<ICoreWebView2BrowserExtension>, then: Then) {
        let Some(ext) = stale.pop() else {
            then();
            return;
        };
        let id = ext_id(&ext);
        tracing::info!(target: "ventus::ubol", %id, "ubol: removing duplicate extension");
        let next = Rc::new(RefCell::new(Some((stale, then))));
        let next_cb = next.clone();
        let ext_cb = ext.clone();
        let id_cb = id.clone();
        let removed = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |err| {
            let Some((stale, then)) = next_cb.borrow_mut().take() else {
                return Ok(());
            };
            if let Err(e) = err {
                tracing::warn!("ubol: duplicate remove failed: {}", e);
                disable_stale(ext_cb.clone(), id_cb.clone(), stale, then);
            } else {
                remove_each(stale, then);
            }
            Ok(())
        }));
        if let Err(e) = unsafe { ext.Remove(&removed) } {
            tracing::warn!("ubol: duplicate remove request failed: {}", e);
            if let Some((stale, then)) = next.borrow_mut().take() {
                disable_stale(ext, id, stale, then);
            }
        }
    }

    fn remove_other_ubol(profile: &ICoreWebView2Profile7, keep: String, then: Then) {
        let then = Rc::new(RefCell::new(Some(then)));
        let then_cb = then.clone();
        let handler =
            ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |err, list| {
                let Some(then) = then_cb.borrow_mut().take() else {
                    return Ok(());
                };
                match (err, list) {
                    (Ok(()), Some(list)) => remove_copies(&list, &keep, then),
                    _ => then(),
                }
                Ok(())
            }));
        if let Err(e) = unsafe { profile.GetBrowserExtensions(&handler) } {
            tracing::warn!("ubol: duplicate scan request failed: {}", e);
            if let Some(then) = then.borrow_mut().take() {
                then();
            }
        }
    }

    fn add(profile: ICoreWebView2Profile7, dir: String, enabled: bool, done: Done) {
        let (path, _path_buf) = to_wide(&dir);
        let done_cb = done.clone();
        let cleanup_profile = profile.clone();
        let handler =
            ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |err, ext| {
                if let Err(e) = err {
                    tracing::warn!("ubol: install failed: {}", e);
                    finish(&done_cb, None);
                    return Ok(());
                }
                let Some(ext) = ext else {
                    tracing::warn!("ubol: install returned no extension");
                    finish(&done_cb, None);
                    return Ok(());
                };
                tracing::info!(target: "ventus::ubol", "ubol: install completed");
                let done = done_cb.clone();
                remove_other_ubol(
                    &cleanup_profile,
                    ext_id(&ext),
                    Box::new(move || set_enabled(ext, enabled, done)),
                );
                Ok(())
            }));
        unsafe {
            if let Err(e) = profile.AddBrowserExtension(path, &handler) {
                tracing::warn!("ubol: install request failed: {}", e);
                finish(&done, None);
            }
        }
    }

    fn reinstall(
        ext: ICoreWebView2BrowserExtension,
        profile: ICoreWebView2Profile7,
        dir: String,
        done: Done,
    ) {
        let done_cb = done.clone();
        let handler = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |err| {
            if let Err(e) = err {
                tracing::warn!("ubol: remove failed: {}", e);
            }
            add(profile.clone(), dir.clone(), true, done_cb.clone());
            Ok(())
        }));
        if let Err(e) = unsafe { ext.Remove(&handler) } {
            tracing::warn!("ubol: remove request failed: {}", e);
            finish(&done, None);
        }
    }

    pub fn sync_ubol(
        wv: &WebView,
        dir: &Path,
        enabled: bool,
        refresh: bool,
        done: Box<dyn FnOnce(Option<String>) + Send + 'static>,
    ) {
        let done = done_box(done);
        if !dir.join("manifest.json").exists() {
            tracing::warn!("ubol: manifest not found at {}", dir.display());
            finish(&done, None);
            return;
        }
        tracing::info!(target: "ventus::ubol", path = %dir.display(), enabled, "ubol: sync requested");
        let Some(profile) = profile(wv) else {
            tracing::warn!("ubol: profile not available");
            finish(&done, None);
            return;
        };
        let add_profile = profile.clone();
        let want = expected_ubol_id(dir);
        let dir = dir.to_string_lossy().to_string();
        let done_cb = done.clone();
        let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
            move |err, list| {
                if let Err(e) = err {
                    tracing::warn!("ubol: extension list failed: {}", e);
                    finish(&done_cb, None);
                    return Ok(());
                }
                // Match our copy by its expected ID (from manifest "key", or folder path
                // fallback), not by name: the first uBOL in the list can be a stale legacy copy.
                let found = list.as_ref().and_then(|list| {
                    let ours = ubol_copies(list)
                        .into_iter()
                        .find(|ext| ext_id(ext) == want)?;
                    Some((list.clone(), ours))
                });
                if let Some((list, ext)) = found {
                    tracing::info!(target: "ventus::ubol", "ubol: existing extension found");
                    let (profile, dir, done) = (add_profile.clone(), dir.clone(), done_cb.clone());
                    let next = Box::new(move || {
                        let mut on = WV2BOOL(0);
                        let on = unsafe { ext.IsEnabled(&mut on) }.is_ok() && on.as_bool();
                        if enabled && !on {
                            // A re-enabled extension never finishes starting; a fresh install does.
                            reinstall(ext, profile, dir, done);
                        } else if refresh && enabled {
                            // Re-adding the same path reloads the unpacked extension and its updated scripts.
                            add(profile, dir, enabled, done);
                        } else {
                            set_enabled(ext, enabled, done);
                        }
                    });
                    remove_copies(&list, &want, next);
                    return Ok(());
                }
                if !enabled {
                    // Ad blocker is off: clean up any legacy/stale copies without installing a new one.
                    let done = done_cb.clone();
                    if let Some(list) = list {
                        remove_copies(&list, "", Box::new(move || finish(&done, None)));
                    } else {
                        finish(&done, None);
                    }
                    return Ok(());
                }
                // Installing removes any other copy once it knows the new ID.
                tracing::info!(target: "ventus::ubol", "ubol: existing extension not found; installing");
                add(add_profile.clone(), dir.clone(), enabled, done_cb.clone());
                Ok(())
            },
        ));
        unsafe {
            if let Err(e) = profile.GetBrowserExtensions(&handler) {
                tracing::warn!("ubol: extension list request failed: {}", e);
                finish(&done, None);
            }
        }
    }
}

/// Chromium extension ID encoding (`crx_file::id_util::GenerateId`):
/// SHA-256 of the input bytes, first 16 bytes, each hex nibble mapped to a-p.
#[cfg_attr(not(windows), allow(dead_code))]
fn id_from_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)[..16]
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| (b'a' + digit) as char)
        .collect()
}

/// Derives the Chromium extension ID from a manifest's `"key"` (Base64-encoded SPKI DER public
/// key), matching `crx_file::id_util::GenerateId`.
#[cfg_attr(not(windows), allow(dead_code))]
fn manifest_key_id(manifest_json: &str) -> Option<String> {
    use base64::Engine as _;
    let value: serde_json::Value = serde_json::from_str(manifest_json).ok()?;
    let key = value.get("key")?.as_str()?.trim();
    if key.is_empty() {
        return None;
    }
    let der = base64::engine::general_purpose::STANDARD.decode(key).ok()?;
    if der.is_empty() {
        return None;
    }
    Some(id_from_bytes(&der))
}

/// The ID Chromium gives an unpacked extension without a manifest `"key"`
/// (`crx_file::id_util::GenerateIdForPath`): SHA-256 of the absolute path as UTF-16 with an
/// upper-case drive letter, first 16 bytes, each hex digit written as a-p.
#[cfg_attr(not(windows), allow(dead_code))]
fn unpacked_id(dir: &Path) -> String {
    let path = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut path: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    if path.get(1) == Some(&(b':' as u16)) && (b'a' as u16..=b'z' as u16).contains(&path[0]) {
        path[0] -= 32;
    }
    let bytes: Vec<u8> = path.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    id_from_bytes(&bytes)
}

/// Expected WebView2 extension ID for `dir`: derived from `manifest.json`'s pinned `"key"` so the
/// ID stays identical across profile, program, portable, and dev folders; falls back to the
/// path-based unpacked ID if `"key"` is absent.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn expected_ubol_id(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("manifest.json"))
        .ok()
        .and_then(|text| manifest_key_id(&text))
        .unwrap_or_else(|| unpacked_id(dir))
}

#[cfg_attr(not(windows), allow(unused_variables))]
pub fn sync_ubol<F>(wv: &WebView, dir: &Path, enabled: bool, refresh: bool, done: F)
where
    F: FnOnce(Option<String>) + Send + 'static,
{
    #[cfg(windows)]
    win::sync_ubol(wv, dir, enabled, refresh, Box::new(done));
    #[cfg(not(windows))]
    done(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    const PINNED_UBOL_MANIFEST_KEY: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAqzZ5bmPi9FxxK/oSlp47yZy8eW9qVC6pNsLDrX3tSM3vWx3gbJdJyAKb28gfT2rCDGcl6e4+Dh2TsPqxX4cwdYoSkS78DemhhD7nCg1jRrsFhY91jXpYVpUILp/2NSa9kpemUBE7iNKlt38/HChL5sGWpvzgfSRvXeoyWcF3ZkDTS+I4tFtYgnHorfhhoEHK2QzdepgW4ahchoQWLtf5Jt8igbNIEO5Evjr3GNyJkB4OylC8IBQRpyQrYrbMLErB/Q1saHUoXgbzaHFPcQeYGW1+RI1PcomjK/kgDyLSUkc/BxyaLG+77Rq2M4edIo1JEsKD92P5A3qcOk6y8tuCEQIDAQAB";
    const PINNED_UBOL_EXTENSION_ID: &str = "nbdogepdfndabfhfhifgmlkkjjffnimb";

    #[test]
    fn bundled_ubol_manifest_has_pinned_key() {
        use base64::Engine as _;

        let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("extensions")
            .join("ubol")
            .join("manifest.json");
        let raw = std::fs::read_to_string(&manifest_path)
            .expect("bundled assets/extensions/ubol/manifest.json must be readable");
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).expect("bundled uBOL manifest.json must be valid JSON");

        let key = parsed
            .get("key")
            .and_then(|v| v.as_str())
            .expect(
                "assets/extensions/ubol/manifest.json is missing the pinned \"key\" field! \
                 Re-add PINNED_UBOL_MANIFEST_KEY after updating uBOL from upstream so the extension ID does not change.",
            );
        assert_eq!(
            key, PINNED_UBOL_MANIFEST_KEY,
            "assets/extensions/ubol/manifest.json \"key\" drifted from PINNED_UBOL_MANIFEST_KEY; \
             keep the exact pinned key across uBOL updates so user profiles keep one stable extension ID"
        );
        assert!(
            parsed["permissions"]
                .as_array()
                .is_some_and(|list| list.iter().any(|p| p == "declarativeNetRequestFeedback")),
            "re-add \"declarativeNetRequestFeedback\" to the uBOL manifest: the shield popup reads the blocked count with it"
        );

        let der = base64::engine::general_purpose::STANDARD
            .decode(key)
            .expect("pinned uBOL manifest \"key\" must be valid Base64");
        // Standard 2048-bit RSA SubjectPublicKeyInfo DER header (OID 1.2.840.113549.1.1.1).
        const RSA_2048_SPKI_PREFIX: &[u8] = &[
            0x30, 0x82, 0x01, 0x22, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d,
            0x01, 0x01, 0x01, 0x05, 0x00,
        ];
        assert_eq!(der.len(), 294, "expected 294-byte RSA-2048 SPKI DER key");
        assert!(
            der.starts_with(RSA_2048_SPKI_PREFIX),
            "pinned uBOL key must be an RSA-2048 SubjectPublicKeyInfo DER public key"
        );

        let id = manifest_key_id(&raw).expect("manifest_key_id must derive an ID from pinned key");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| (b'a'..=b'p').contains(&b)));
        assert_eq!(id, PINNED_UBOL_EXTENSION_ID);
    }

    #[test]
    fn expected_ubol_id_is_same_across_paths_when_key_is_pinned() {
        let root = std::env::temp_dir().join(format!("ventus-ubol-key-{}", uuid::Uuid::new_v4()));
        let profile_dir = root.join("profile").join("extensions").join("ubol");
        let program_dir = root
            .join("program")
            .join("assets")
            .join("extensions")
            .join("ubol");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(&program_dir).unwrap();

        let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("extensions")
            .join("ubol")
            .join("manifest.json");
        std::fs::copy(&bundled, profile_dir.join("manifest.json")).unwrap();
        std::fs::copy(&bundled, program_dir.join("manifest.json")).unwrap();

        assert_ne!(
            unpacked_id(&profile_dir),
            unpacked_id(&program_dir),
            "path-based IDs should differ between profile and program folders"
        );
        assert_eq!(expected_ubol_id(&profile_dir), PINNED_UBOL_EXTENSION_ID);
        assert_eq!(expected_ubol_id(&program_dir), PINNED_UBOL_EXTENSION_ID);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn expected_ubol_id_falls_back_to_path_without_key() {
        let root = std::env::temp_dir().join(format!("ventus-ubol-nokey-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("manifest.json"),
            r#"{"manifest_version":3,"version":"1.0"}"#,
        )
        .unwrap();

        assert_eq!(expected_ubol_id(&root), unpacked_id(&root));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manifest_key_id_rejects_missing_or_invalid_key() {
        assert_eq!(manifest_key_id("{}"), None);
        assert_eq!(manifest_key_id(r#"{"key":""}"#), None);
        assert_eq!(manifest_key_id(r#"{"key":"   "}"#), None);
        assert_eq!(manifest_key_id(r#"{"key":"not!valid!base64"}"#), None);
        assert_eq!(manifest_key_id("not json"), None);
    }

    #[test]
    #[cfg(windows)]
    fn unpacked_id_matches_chromium() {
        // The formula was checked against IDs WebView2 assigned; the second path also
        // checks slash and drive-letter normalization.
        let cases = [
            (
                r"C:\Program Files\Ventus\assets\extensions\ubol",
                "kjkniiajhmfileakmafcclelghoihcld",
            ),
            (
                "c:/Ventus/data/extensions/ubol",
                "jfddppjdjpgagmgpanifejhgdfnbodib",
            ),
        ];
        for (dir, id) in cases {
            assert_eq!(unpacked_id(Path::new(dir)), id);
        }
    }
}
