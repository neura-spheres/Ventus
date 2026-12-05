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

    /// An unpacked extension's ID comes from its path, so uBOL loaded from another folder
    /// (the program folder, when copying into the profile failed) runs as a second uBOL.
    /// Its blocks win over our allow rules and site exceptions, and turning the blocker off
    /// only reaches one copy, so drop every copy but `keep`, then run `then`.
    fn remove_copies(list: &ICoreWebView2BrowserExtensionList, keep: &str, then: Then) {
        let stale = ubol_copies(list)
            .into_iter()
            .filter(|ext| ext_id(ext) != keep)
            .collect();
        remove_each(stale, then);
    }

    type Then = Box<dyn FnOnce()>;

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
        let removed = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |err| {
            if let Err(e) = err {
                tracing::warn!("ubol: duplicate remove failed: {}", e);
            }
            if let Some((stale, then)) = next_cb.borrow_mut().take() {
                remove_each(stale, then);
            }
            Ok(())
        }));
        if let Err(e) = unsafe { ext.Remove(&removed) } {
            tracing::warn!("ubol: duplicate remove request failed: {}", e);
            if let Some((stale, then)) = next.borrow_mut().take() {
                remove_each(stale, then);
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
        let want = unpacked_id(dir);
        let dir = dir.to_string_lossy().to_string();
        let done_cb = done.clone();
        let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
            move |err, list| {
                if let Err(e) = err {
                    tracing::warn!("ubol: extension list failed: {}", e);
                    finish(&done_cb, None);
                    return Ok(());
                }
                // Match our copy by the ID its folder gives, not by name: the first uBOL in
                // the list can be a stale copy from another folder.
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

/// The ID Chromium gives an unpacked extension (`crx_file::id_util::GenerateIdForPath`):
/// SHA-256 of the absolute path as UTF-16 with an upper-case drive letter, first 16 bytes,
/// each hex digit written as a-p.
#[cfg_attr(not(windows), allow(dead_code))]
fn unpacked_id(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let path = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut path: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    if path.get(1) == Some(&(b':' as u16)) && (b'a' as u16..=b'z' as u16).contains(&path[0]) {
        path[0] -= 32;
    }
    let bytes: Vec<u8> = path.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    Sha256::digest(bytes)[..16]
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| (b'a' + digit) as char)
        .collect()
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
