//! Native MSHTML surfaces. Only the runtime owns processes, pipe handles and layout.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    process::{Child, ChildStdin, Command, Stdio},
};
use tao::event_loop::EventLoopProxy;
use uuid::Uuid;
use windows::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled},
        WindowsAndMessaging::{GetWindow, GetWindowThreadProcessId, GW_ENABLEDPOPUP, GW_OWNER},
    },
};

const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/VentusLegacy.exe"));
const FILE_SHARE_READ: u32 = 1;
const CREATE_NO_WINDOW: u32 = 0x08000000;
const IPC_PREFIX: &str = "VENTUS_LEGACY ";

pub(super) struct Host {
    _helper: Option<HelperFile>,
    instance: Uuid,
    owner: HWND,
    modal: Option<HWND>,
    child: Child,
    stdin: ChildStdin,
    bounds: Option<(i32, i32, u32, u32)>,
}

// Only delete the exact files we created. Covers failed launches, tab closure
// and browser shutdown (which can exit before background threads finish).
struct HelperFile(std::path::PathBuf);

impl Drop for HelperFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn enabled_popup(owner: HWND) -> Option<HWND> {
    let popup = unsafe { GetWindow(owner, GW_ENABLEDPOPUP) };
    (popup.0 != 0 && popup != owner).then_some(popup)
}

fn popup_pid(popup: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(popup, Some(&mut pid)) };
    pid
}

fn restore_input_if_clear(owner: HWND) {
    if !unsafe { IsWindowEnabled(owner) }.as_bool() && enabled_popup(owner).is_none() {
        unsafe {
            let _ = EnableWindow(owner, true);
        }
    }
}

// The per-window host map keeps verified ownership until normal dismissal or
// helper exit. Either can be the last event in a group of overlapping alerts.
pub(super) fn dialog_changed(
    hosts: &mut HashMap<String, Host>,
    tab_id: &str,
    instance: Uuid,
    popup: Option<isize>,
) {
    let Some(host) = hosts.get_mut(tab_id).filter(|h| h.instance == instance) else {
        return;
    };
    if let Some(hwnd) = popup {
        host.modal = Some(HWND(hwnd));
        return;
    }
    if host.modal.take().is_none() {
        return;
    }
    let owner = host.owner;
    // Windows can re-enable the shared parent when the first dialog closes,
    // even though another helper still has a live modal.
    let remaining = hosts.values().any(|h| {
        h.modal.is_some_and(|hwnd| {
            popup_pid(hwnd) == h.child.id() && unsafe { GetWindow(hwnd, GW_OWNER) } == owner
        })
    });
    if remaining {
        if unsafe { IsWindowEnabled(owner) }.as_bool() {
            unsafe {
                let _ = EnableWindow(owner, false);
            }
        }
    } else {
        restore_input_if_clear(owner);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // 1-3: bad start or .NET error, 4: page left the site, 0xE0434352: .NET
        // crash. Anything else usually means another program ended it.
        if let Ok(Some(status)) = self.child.try_wait() {
            tracing::warn!(target: "ventus::legacy", code = ?status.code().map(|c| format!("{c:#x}")), "legacy helper exited");
        }
        // A crash can destroy the popup before EOF. Only fall back to ownership
        // verified for this helper, never to tab visibility or active-tab state.
        let restore = self.modal.is_some()
            || enabled_popup(self.owner).is_some_and(|popup| popup_pid(popup) == self.child.id());
        let _ = self.child.kill();
        if self.child.wait().is_ok() && restore {
            // Restore focus before WebView2 tries MoveFocus on the replacement view.
            restore_input_if_clear(self.owner);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum HostMessage {
    Page(String, String, bool, bool),
    Shortcut(u32),
    Dialog(i32),
    PointerDown,
    MouseMove,
}

fn shortcut_code(vk: u32, mods: usize, repeat: bool) -> Option<u32> {
    if !repeat && mods == MOD_ALT {
        return match vk {
            0x25 => Some(SC_BACK as u32),
            0x27 => Some(SC_FORWARD as u32),
            _ => None,
        };
    }
    let code = msg_shortcut(vk, mods, repeat);
    (code != SC_NONE).then_some(code as u32)
}

fn decode_payload(payload: &str) -> Option<HostMessage> {
    let mut parts = payload.split(' ');
    match parts.next()? {
        "P" => {
            let url = String::from_utf8(STANDARD.decode(parts.next()?).ok()?).ok()?;
            let title = String::from_utf8(STANDARD.decode(parts.next()?).ok()?).ok()?;
            let flags = parts.next()?;
            if !matches!(flags, "00" | "01" | "10" | "11") || parts.next().is_some() {
                return None;
            }
            Some(HostMessage::Page(
                url,
                title,
                flags.starts_with('1'),
                flags.ends_with('1'),
            ))
        }
        "K" => {
            let vk = parts.next()?.parse::<u32>().ok()?;
            let mods = parts.next()?.parse::<usize>().ok()?;
            let repeat = match parts.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            if parts.next().is_some() {
                return None;
            }
            Some(HostMessage::Shortcut(shortcut_code(vk, mods, repeat)?))
        }
        "M" if parts.next().is_none() => Some(HostMessage::PointerDown),
        "H" if parts.next().is_none() => Some(HostMessage::MouseMove),
        "D" => {
            let hwnd = parts.next()?.parse::<i32>().ok()?;
            parts.next().is_none().then_some(HostMessage::Dialog(hwnd))
        }
        _ => None,
    }
}

/// Best-effort cleanup of `legacy-*` helper directories left behind by a hard crash.
/// Any helper still in use by another Ventus window stays locked on Windows and is skipped.
pub(super) fn cleanup_orphans(data_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("legacy-") {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let exe = path.join("VentusLegacy.exe");
        if exe.exists() && std::fs::remove_file(&exe).is_err() {
            continue;
        }
        let _ = std::fs::remove_dir(&path);
    }
}

impl Host {
    pub(super) fn start(
        window: &tao::window::Window,
        tab: &browser::tab::Tab,
        proxy: EventLoopProxy<AppEvent>,
    ) -> anyhow::Result<Self> {
        let instance = tab
            .legacy
            .ok_or_else(|| anyhow::anyhow!("Missing instance"))?;
        let tab_id = tab.id.clone();
        let url = STANDARD.encode(&tab.url);
        // Never launch a pre-existing helper from PATH or a modified file. Keep a
        // read lock through CreateProcess. No URL in the process arguments.
        let verified = |exe: &std::path::Path| -> anyhow::Result<std::fs::File> {
            let mut lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(exe)?;
            let mut bytes = Vec::with_capacity(HOST.len());
            lock.read_to_end(&mut bytes)?;
            anyhow::ensure!(bytes == HOST, "Invalid legacy host");
            Ok(lock)
        };
        // Prefer the installer's copy next to ventus.exe. Endpoint security
        // (e.g. CrowdStrike) treats a fresh .exe written to AppData and run at
        // once as a dropper. Portable or mismatched installs fall back to that.
        let installed = std::env::current_exe()?.with_file_name("VentusLegacy.exe");
        let (exe, helper, lock) = match verified(&installed) {
            Ok(lock) => (installed, None, lock),
            Err(_) => {
                let dir = utils::platform::data_dir().join(format!("legacy-{instance}"));
                std::fs::create_dir(&dir)?;
                let exe = dir.join("VentusLegacy.exe");
                let helper = HelperFile(exe.clone());
                std::fs::File::create_new(&exe)?.write_all(HOST)?;
                let lock = verified(&exe)?;
                (exe, Some(helper), lock)
            }
        };
        tracing::info!(target: "ventus::legacy", path = %exe.display(), "starting legacy helper");
        let mut child = Command::new(&exe)
            .current_dir(exe.parent().unwrap_or(std::path::Path::new(".")))
            .arg((window.hwnd() as isize).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        drop(lock);
        let mut stdin = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        writeln!(stdin, "{url}")?;
        let owner = window.hwnd() as isize;
        let pid = child.id();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                        let Some(payload) = trimmed.strip_prefix(IPC_PREFIX) else {
                            // Ignore stray stdout emitted by loaded ActiveX/COM DLLs.
                            tracing::debug!(tab_id = %tab_id, "Ignored non-protocol legacy stdout line");
                            continue;
                        };
                        let Some(msg) = decode_payload(payload) else {
                            tracing::warn!(tab_id = %tab_id, "Malformed legacy protocol line; closing host");
                            break;
                        };
                        let event = match msg {
                            HostMessage::Page(u, t, b, f) => AppEvent::LegacyUpdate {
                                tab_id: tab_id.clone(),
                                instance,
                                page: Some((u, t, b, f)),
                            },
                            HostMessage::Shortcut(code) => AppEvent::Shortcut { code },
                            HostMessage::Dialog(hwnd) => {
                                // The notification is only a hint. Verify the actual owner
                                // and PID here, before a queued event or EOF can race it.
                                let owner = HWND(owner);
                                let popup = HWND(hwnd as isize);
                                let verified = hwnd != 0
                                    && !unsafe { IsWindowEnabled(owner) }.as_bool()
                                    && popup_pid(popup) == pid
                                    && unsafe { GetWindow(popup, GW_OWNER) } == owner;
                                if hwnd != 0 && !verified {
                                    continue;
                                }
                                AppEvent::LegacyDialog {
                                    tab_id: tab_id.clone(),
                                    instance,
                                    popup: verified.then_some(popup.0),
                                }
                            }
                            HostMessage::PointerDown => {
                                AppEvent::Chrome(ChromeCommand::ContentPointerDown)
                            }
                            HostMessage::MouseMove => {
                                AppEvent::Chrome(ChromeCommand::SidebarAutoClose)
                            }
                        };
                        if proxy.send_event(event).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(tab_id = %tab_id, "Legacy stdout read error: {err}");
                        break;
                    }
                }
            }
            let _ = proxy.send_event(AppEvent::LegacyUpdate {
                tab_id,
                instance,
                page: None,
            });
        });
        Ok(Self {
            _helper: helper,
            instance,
            owner: HWND(owner),
            modal: None,
            child,
            stdin,
            bounds: None,
        })
    }

    pub(super) fn send(&mut self, command: &str) {
        let _ = writeln!(self.stdin, "{command}");
    }

    fn current(&self, state: &AppState, id: &str) -> bool {
        state.tab_manager.get_tab(id).and_then(|t| t.legacy) == Some(self.instance)
    }
}

pub(super) fn retire_orphans(hosts: &mut HashMap<String, Host>, state: &AppState) {
    hosts.retain(|id, host| host.current(state, id));
}

pub(super) fn sync(
    hosts: &mut HashMap<String, Host>,
    state: &AppState,
    window: &tao::window::Window,
    config: &LayoutConfig,
    proxy: &EventLoopProxy<AppEvent>,
) {
    if hosts.is_empty() {
        return;
    }
    let enabled = state.trust.lock().unwrap().legacy_enabled;
    let layout = AppLayout::calculate(
        layout_size(window, state),
        window.scale_factor(),
        state,
        config,
    );
    let r = layout.content;
    hosts.retain(|id, host| {
        if !host.current(state, id) {
            return false;
        }
        if !enabled || state.tab_manager.tab_is_incognito(id) {
            let _ = proxy.send_event(AppEvent::LegacyUpdate {
                tab_id: id.clone(),
                instance: host.instance,
                page: None,
            });
            return false;
        }
        let visible = state.tab_manager.active_tab_id.as_ref() == Some(id)
            && !state.minimized
            && !chrome_owns_content(state);
        let bounds = visible.then_some((r.x, r.y, r.width, r.height));
        if bounds != host.bounds {
            host.bounds = bounds;
            match bounds {
                Some((x, y, w, h)) => host.send(&format!("{x} {y} {w} {h}")),
                None => host.send("hide"),
            }
        }
        true
    });
}

// A final WebView callback may already be queued when switching engines.
pub(super) fn stale(event: &AppEvent, state: &AppState) -> bool {
    let id = match event {
        AppEvent::ContentNav { tab_id, .. }
        | AppEvent::ContentNavState { tab_id, .. }
        | AppEvent::ContentLoadStart { tab_id, .. }
        | AppEvent::ContentLoadEnd { tab_id, .. }
        | AppEvent::ContentLoadProgress { tab_id, .. }
        | AppEvent::ContentLoadStalled { tab_id, .. }
        | AppEvent::ContentBlackProbe { tab_id, .. }
        | AppEvent::ContentNavigationFailed { tab_id, .. }
        | AppEvent::ContentStrictBlocked { tab_id, .. }
        | AppEvent::ContentMetadata { tab_id, .. }
        | AppEvent::ContentTitle { tab_id, .. }
        | AppEvent::UpgradeHttp { tab_id, .. }
        | AppEvent::HttpsUpgradeFailed { tab_id, .. }
        | AppEvent::ContentProcessFailed { tab_id, .. }
        | AppEvent::ContentFirstPaint { tab_id, .. }
        | AppEvent::DownloadNavigation { tab_id, .. }
        | AppEvent::AbortedNavRetry { tab_id, .. }
        | AppEvent::ContentAudioPlaying { tab_id, .. }
        | AppEvent::ContentContextMenu { tab_id, .. }
        | AppEvent::PermissionPrompt { tab_id, .. }
        | AppEvent::NativeDialogPrompt { tab_id, .. }
        | AppEvent::MediaHover { tab_id, .. }
        | AppEvent::PwdFillRequest { tab_id, .. }
        | AppEvent::PwdCapture { tab_id, .. }
        | AppEvent::PwdSignupForm { tab_id, .. }
        | AppEvent::PwdOfferHide { tab_id } => tab_id,
        _ => return false,
    };
    state
        .tab_manager
        .get_tab(id)
        .is_some_and(|tab| tab.legacy.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_payload_parses_page_shortcuts_and_pointer_events() {
        let url = STANDARD.encode("http://portal.test:8080/login.jsp");
        let title = STANDARD.encode("Login IE11");
        assert_eq!(
            decode_payload(&format!("P {url} {title} 10")),
            Some(HostMessage::Page(
                "http://portal.test:8080/login.jsp".into(),
                "Login IE11".into(),
                true,
                false,
            ))
        );
        assert_eq!(
            decode_payload("K 122 0 0"),
            Some(HostMessage::Shortcut(SC_FULLSCREEN as u32))
        );
        assert_eq!(
            decode_payload("K 37 4 0"),
            Some(HostMessage::Shortcut(SC_BACK as u32))
        );
        assert_eq!(
            decode_payload("K 39 4 0"),
            Some(HostMessage::Shortcut(SC_FORWARD as u32))
        );
        assert_eq!(decode_payload("M"), Some(HostMessage::PointerDown));
        assert_eq!(decode_payload("H"), Some(HostMessage::MouseMove));
        assert_eq!(decode_payload("D 123"), Some(HostMessage::Dialog(123)));
        assert_eq!(decode_payload("D 0"), Some(HostMessage::Dialog(0)));
        assert_eq!(decode_payload("D invalid"), None);
        assert_eq!(decode_payload("D 1 extra"), None);

        assert_eq!(decode_payload(&format!("P {url} {title} 12")), None);
        assert_eq!(decode_payload(&format!("P {url} {title} 10 extra")), None);
        assert_eq!(decode_payload("K 65 1 0"), None); // Ctrl+A not forwarded
        assert_eq!(decode_payload("M extra"), None);
        assert_eq!(decode_payload("UNKNOWN"), None);
    }

    #[test]
    fn stale_filters_webview2_events_only_for_legacy_tabs() {
        let dir = std::env::temp_dir().join(format!("ventus-legacy-stale-{}", Uuid::new_v4()));
        let conn = database::in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let mut state = AppState::new(
            conn,
            config::AppSettings::default(),
            &dir,
            "test".into(),
            "test".into(),
        );
        let tab_id = state.tab_manager.active_tab_id.clone().unwrap();
        let events = [
            AppEvent::ContentTitle {
                tab_id: tab_id.clone(),
                title: "WebView2".into(),
            },
            AppEvent::DownloadNavigation {
                tab_id: tab_id.clone(),
                url: "http://example.com/a.zip".into(),
                source: "http://example.com".into(),
            },
            AppEvent::ContentAudioPlaying {
                tab_id: tab_id.clone(),
                playing: true,
            },
            AppEvent::PermissionPrompt {
                id: "1".into(),
                tab_id: tab_id.clone(),
                origin: "https://example.com".into(),
                key: "notifications".into(),
            },
            AppEvent::NativeDialogPrompt {
                id: "2".into(),
                tab_id: tab_id.clone(),
                auth_origin: Some("https://example.com".into()),
                payload: serde_json::json!({
                    "kind": "basic_auth",
                    "id": "2",
                    "tabId": tab_id,
                    "origin": "https://example.com",
                }),
            },
            AppEvent::PwdFillRequest {
                tab_id: tab_id.clone(),
                origin: "https://example.com".into(),
                field: None,
            },
            AppEvent::PwdOfferHide {
                tab_id: tab_id.clone(),
            },
        ];
        for ev in &events {
            assert!(!stale(ev, &state));
        }
        state.tab_manager.get_tab_mut(&tab_id).unwrap().legacy = Some(Uuid::new_v4());
        for ev in &events {
            assert!(stale(ev, &state));
        }
        assert!(!stale(
            &AppEvent::LegacyUpdate {
                tab_id,
                instance: Uuid::new_v4(),
                page: None,
            },
            &state
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
