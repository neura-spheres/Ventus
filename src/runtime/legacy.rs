//! Native MSHTML surfaces. Only the runtime owns processes, pipe handles and layout.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    process::{Child, Command, Stdio},
    sync::mpsc,
};
use tao::event_loop::EventLoopProxy;
use uuid::Uuid;

const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/VentusLegacy.exe"));

pub(super) struct Host {
    _helper: Option<HelperFile>,
    instance: Uuid,
    child: Child,
    commands: mpsc::Sender<String>,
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

impl Drop for Host {
    fn drop(&mut self) {
        // 1-3: bad start or .NET error, 4: page left the site, 0xE0434352: .NET
        // crash. Anything else usually means another program ended it.
        if let Ok(Some(status)) = self.child.try_wait() {
            tracing::warn!(target: "ventus::legacy", code = ?status.code().map(|c| format!("{c:#x}")), "legacy helper exited");
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn decode(line: &str) -> Option<(String, String, bool, bool)> {
    let mut parts = line.split(' ');
    let url = String::from_utf8(STANDARD.decode(parts.next()?).ok()?).ok()?;
    let title = String::from_utf8(STANDARD.decode(parts.next()?).ok()?).ok()?;
    let flags = parts.next()?;
    if !matches!(flags, "00" | "01" | "10" | "11") || parts.next().is_some() {
        return None;
    }
    Some((url, title, flags.starts_with('1'), flags.ends_with('1')))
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
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(exe)?;
            anyhow::ensure!(std::fs::read(exe)? == HOST, "Invalid legacy host");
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
                let mut file = std::fs::File::create_new(&exe)?;
                let helper = HelperFile(exe.clone());
                file.write_all(HOST)?;
                drop(file);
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
            .creation_flags(0x08000000)
            .spawn()?;
        drop(lock);
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (commands, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            if writeln!(input, "{url}").is_err() {
                return;
            }
            for command in rx {
                if writeln!(input, "{command}").is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let Some(page) = decode(&line) else {
                    break;
                };
                if proxy
                    .send_event(AppEvent::LegacyUpdate {
                        tab_id: tab_id.clone(),
                        instance,
                        page: Some(page),
                    })
                    .is_err()
                {
                    break;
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
            child,
            commands,
            bounds: None,
        })
    }

    pub(super) fn send(&self, command: &str) {
        let _ = self.commands.send(command.to_owned());
    }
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
        if state.tab_manager.get_tab(id).and_then(|t| t.legacy) != Some(host.instance) {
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
        | AppEvent::ContentFirstPaint { tab_id, .. } => tab_id,
        _ => return false,
    };
    state
        .tab_manager
        .get_tab(id)
        .is_some_and(|tab| tab.legacy.is_some())
}
