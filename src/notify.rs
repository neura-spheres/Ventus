pub(crate) const APP_ID: &str = "NeuraSpheres.Ventus";

#[derive(Default)]
pub struct TaskbarAttention {
    flashing: bool,
}

impl TaskbarAttention {
    fn start(&mut self, foreground: bool, silent: bool) -> bool {
        if self.flashing || foreground || silent {
            return false;
        }
        self.flashing = true;
        true
    }

    fn stop(&mut self) -> bool {
        std::mem::take(&mut self.flashing)
    }

    pub fn request(&mut self, window: &tao::window::Window, silent: bool) {
        #[cfg(windows)]
        if window.is_visible() && self.start(imp::is_foreground(window), silent) {
            imp::flash_taskbar(window, true);
            tracing::debug!(target: "ventus::notifications", "taskbar attention requested");
        }
        #[cfg(not(windows))]
        let _ = (window, silent);
    }

    pub fn clear(&mut self, window: &tao::window::Window) {
        #[cfg(windows)]
        if self.stop() {
            imp::flash_taskbar(window, false);
            tracing::debug!(target: "ventus::notifications", "taskbar attention cleared");
        }
        #[cfg(not(windows))]
        let _ = window;
    }
}

#[cfg(any(windows, test))]
const MAX_TOAST_TITLE_CHARS: usize = 200;
#[cfg(any(windows, test))]
const MAX_TOAST_BODY_CHARS: usize = 500;
#[cfg(any(windows, test))]
const MAX_TOAST_SITE_CHARS: usize = 100;

/// Strips XML-1.0-illegal control/non-character codepoints and caps length before toast XML escaping.
#[cfg(any(windows, test))]
fn sanitize_toast_text(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars().filter(|&c| {
        (!c.is_control() || matches!(c, '\t' | '\n' | '\r'))
            && !matches!(c, '\u{FFFE}' | '\u{FFFF}')
    });
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use tao::platform::windows::WindowExtWindows;
    use windows::core::{IInspectable, HSTRING, PCWSTR};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FlashWindowEx, GetForegroundWindow, FLASHWINFO, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY,
    };
    use windows::UI::Notifications::{
        ToastDismissedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
    };

    static TOASTS: OnceLock<Mutex<HashMap<String, ToastNotification>>> = OnceLock::new();
    static NOTIFIER: OnceLock<ToastNotifier> = OnceLock::new();

    pub fn is_foreground(window: &tao::window::Window) -> bool {
        !window.is_minimized() && unsafe { GetForegroundWindow() } == HWND(window.hwnd())
    }

    pub fn flash_taskbar(window: &tao::window::Window, enabled: bool) {
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: HWND(window.hwnd()),
            dwFlags: if enabled {
                FLASHW_TRAY | FLASHW_TIMERNOFG
            } else {
                FLASHW_STOP
            },
            uCount: if enabled { u32::MAX } else { 0 },
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }

    fn toasts() -> &'static Mutex<HashMap<String, ToastNotification>> {
        TOASTS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn notifier() -> Option<&'static ToastNotifier> {
        if NOTIFIER.get().is_none() {
            if let Ok(n) =
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(super::APP_ID))
            {
                let _ = NOTIFIER.set(n);
            }
        }
        NOTIFIER.get()
    }

    pub fn register_aumid(data_dir: &std::path::Path) {
        use windows::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
            REG_OPTION_NON_VOLATILE,
        };
        let subkey = wide(&format!(
            "Software\\Classes\\AppUserModelId\\{}",
            super::APP_ID
        ));
        let icon_path = ensure_toast_icon(data_dir);
        unsafe {
            let mut hkey = HKEY::default();
            let created = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if created.is_err() {
                return;
            }
            set_reg_sz(hkey, "DisplayName", "Ventus");
            if let Some(path) = icon_path.as_deref().and_then(|p| p.to_str()) {
                set_reg_sz(hkey, "IconUri", path);
            }
            let _ = RegCloseKey(hkey);
        }
    }

    unsafe fn set_reg_sz(hkey: windows::Win32::System::Registry::HKEY, name: &str, value: &str) {
        use windows::Win32::System::Registry::{RegSetValueExW, REG_SZ};
        let name_w = wide(name);
        let value_w = wide(value);
        let bytes = std::slice::from_raw_parts(value_w.as_ptr() as *const u8, value_w.len() * 2);
        let _ = RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, REG_SZ, Some(bytes));
    }

    fn ensure_toast_icon(data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
        const ICON_BYTES: &[u8] = include_bytes!("../public/ventus.png");
        let path = data_dir.join("ventus_toast_icon.png");
        let up_to_date = std::fs::metadata(&path)
            .map(|m| m.len() == ICON_BYTES.len() as u64)
            .unwrap_or(false);
        if !up_to_date && std::fs::write(&path, ICON_BYTES).is_err() {
            return None;
        }
        Some(path)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        id: &str,
        title: &str,
        body: &str,
        site: &str,
        icon: &str,
        silent: bool,
        mut on_click: Box<dyn FnMut() + Send + 'static>,
        mut on_close: Box<dyn FnMut() + Send + 'static>,
    ) {
        let Some(notifier) = notifier() else { return };
        let title = super::sanitize_toast_text(title, super::MAX_TOAST_TITLE_CHARS);
        let body = super::sanitize_toast_text(body, super::MAX_TOAST_BODY_CHARS);
        let site = super::sanitize_toast_text(site, super::MAX_TOAST_SITE_CHARS);
        let image = image_xml(icon);
        let site = site_xml(&site);
        let audio = if silent {
            "<audio silent=\"true\"/>"
        } else {
            ""
        };
        let xml = format!(
            "<toast><visual><binding template=\"ToastGeneric\">{}<text>{}</text><text>{}</text>{}</binding></visual>{}</toast>",
            image,
            esc(&title),
            esc(&body),
            site,
            audio
        );
        let Ok(doc) = XmlDocument::new() else { return };
        if doc.LoadXml(&HSTRING::from(xml)).is_err() {
            return;
        }
        let Ok(toast) = ToastNotification::CreateToastNotification(&doc) else {
            return;
        };
        let _ = toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, _| {
                on_click();
                Ok(())
            },
        ));
        let id_close = id.to_string();
        let _ = toast.Dismissed(&TypedEventHandler::<
            ToastNotification,
            ToastDismissedEventArgs,
        >::new(move |_, _| {
            on_close();
            if let Ok(mut m) = toasts().lock() {
                m.remove(&id_close);
            }
            Ok(())
        }));
        if notifier.Show(&toast).is_ok() {
            if let Ok(mut m) = toasts().lock() {
                m.insert(id.to_string(), toast);
            }
        }
    }

    pub fn hide(id: &str) {
        let toast = toasts().lock().ok().and_then(|mut m| m.remove(id));
        if let (Some(toast), Some(notifier)) = (toast, notifier()) {
            let _ = notifier.Hide(&toast);
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    fn image_xml(icon: &str) -> String {
        let icon = icon.trim();
        if icon.is_empty() {
            return String::new();
        }
        format!(
            "<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"{}\"/>",
            esc(icon)
        )
    }

    fn site_xml(site: &str) -> String {
        let site = site.trim();
        if site.is_empty() {
            return String::new();
        }
        format!("<text placement=\"attribution\">{}</text>", esc(site))
    }
}

#[cfg(windows)]
pub use imp::{hide, register_aumid, show};

#[cfg(not(windows))]
pub fn register_aumid(_data_dir: &std::path::Path) {}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
pub fn show(
    _id: &str,
    _title: &str,
    _body: &str,
    _site: &str,
    _icon: &str,
    _silent: bool,
    _on_click: Box<dyn FnMut() + Send + 'static>,
    _on_close: Box<dyn FnMut() + Send + 'static>,
) {
}

#[cfg(not(windows))]
pub fn hide(_id: &str) {}

#[cfg(test)]
mod tests {
    use super::TaskbarAttention;

    #[test]
    fn background_alerts_coalesce_until_the_window_is_acknowledged() {
        let mut attention = TaskbarAttention::default();
        assert!(!attention.start(true, false));
        assert!(!attention.start(false, true));
        assert!(attention.start(false, false));
        assert!(!attention.start(false, false));
        assert!(attention.stop());
        assert!(!attention.stop());
        assert!(attention.start(false, false));
    }

    #[test]
    fn sanitize_toast_text_strips_xml_control_chars_and_caps_length() {
        assert_eq!(
            super::sanitize_toast_text("hi\0\x07\x1b\u{FFFE}\u{FFFF}\nthere\t!", 50),
            "hi\nthere\t!"
        );
        let exact = "a".repeat(super::MAX_TOAST_TITLE_CHARS);
        assert_eq!(
            super::sanitize_toast_text(&exact, super::MAX_TOAST_TITLE_CHARS),
            exact
        );
        let long = "a".repeat(250);
        let capped = super::sanitize_toast_text(&long, super::MAX_TOAST_TITLE_CHARS);
        assert_eq!(capped.chars().count(), super::MAX_TOAST_TITLE_CHARS + 1);
        assert!(capped.ends_with('…'));
        assert_eq!(super::sanitize_toast_text("🔥🔥🔥🔥🔥", 3), "🔥🔥🔥…");
    }
}
