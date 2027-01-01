struct UrlServer {
    path: std::path::PathBuf,
    _thread: std::thread::JoinHandle<()>,
}

impl Drop for UrlServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(windows)]
fn set_app_id() {
    let id: Vec<u16> = notify::APP_ID
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let _ = unsafe {
        windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(windows::core::PCWSTR(
            id.as_ptr(),
        ))
    };
}

#[cfg(not(windows))]
fn set_app_id() {}

#[cfg(windows)]
fn show_startup_error(msg: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let _wd_pause = pause_watchdog();
    let title: Vec<u16> = "Ventus".encode_utf16().chain(std::iter::once(0)).collect();
    let msg: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            HWND(0),
            PCWSTR(msg.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn show_startup_error(msg: &str) {
    eprintln!("{msg}");
}

fn normalize_launch_url(url: &str) -> String {
    launch_url(url).unwrap_or_else(|| url.trim().to_string())
}

fn launch_url(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("file://")
        || url.starts_with("neura://")
    {
        return Some(url.to_string());
    }
    let path = std::path::Path::new(url);
    if path.is_absolute() && path.exists() {
        if let Ok(file_url) = url::Url::from_file_path(path) {
            return Some(file_url.to_string());
        }
    }
    None
}

fn url_server_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("url-server.txt")
}

#[cfg(windows)]
fn start_url_server(
    data_dir: &std::path::Path,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    show_ack: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
) -> Option<UrlServer> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let addr = listener.local_addr().ok()?;
    let path = url_server_path(data_dir);
    std::fs::write(&path, addr.to_string()).ok()?;
    let thread = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let mut s = String::new();
            {
                let mut reader = std::io::Read::take(&mut stream, 8192);
                if std::io::Read::read_to_string(&mut reader, &mut s).is_err() {
                    continue;
                }
            }
            let Some(url) = launch_url(&s) else {
                continue;
            };
            let (lock, cv) = &*show_ack;
            let seq = lock.lock().map(|g| *g).unwrap_or(0);
            let show_sent = proxy.send_event(AppEvent::ShowWindow).is_ok();
            let _ = proxy.send_event(AppEvent::Chrome(ChromeCommand::OpenInNewTab { url }));
            if show_sent {
                if let Ok(guard) = lock.lock() {
                    let _ =
                        cv.wait_timeout_while(guard, Duration::from_millis(500), |v| *v == seq);
                }
            }
            let _ = std::io::Write::write_all(&mut stream, b"1");
            let _ = std::io::Write::flush(&mut stream);
        }
    });
    Some(UrlServer {
        path,
        _thread: thread,
    })
}

#[cfg(not(windows))]
fn start_url_server(
    _data_dir: &std::path::Path,
    _proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    _show_ack: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
) -> Option<UrlServer> {
    None
}

#[cfg(windows)]
fn claim_instance(
    new_window: bool,
    url: Option<&str>,
    data_dir: &std::path::Path,
) -> windows::Win32::Foundation::HANDLE {
    use windows::Win32::Foundation::HANDLE;
    // A throwaway test profile is not the profile this lock protects.
    let throwaway = cfg!(debug_assertions) && std::env::var_os("VENTUS_DATA_DIR").is_some();
    if new_window || throwaway {
        return HANDLE(0);
    }
    use windows::core::w;
    use windows::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::CreateMutexW,
    };

    let handle =
        unsafe { CreateMutexW(None, true, w!("Local\\VentusProfileLock")) }.unwrap_or(HANDLE(0));
    if !handle.is_invalid() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        tracing::warn!("Ventus is already running");
        if let Some(url) = url.and_then(launch_url) {
            if !send_launch_url(data_dir, &url) {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe)
                        .arg("--new-window")
                        .arg("--url")
                        .arg(url)
                        .spawn();
                }
            }
        }
        std::process::exit(0);
    }
    handle
}

#[cfg(not(windows))]
fn claim_instance(_new_window: bool, _url: Option<&str>, _data_dir: &std::path::Path) {}

#[cfg(windows)]
fn send_launch_url(data_dir: &std::path::Path, url: &str) -> bool {
    // Windows only lets the app the user just launched take focus; pass that on to the
    // running window, as Chromium's process singleton does.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX);
    }
    for _ in 0..20 {
        if let Ok(addr) = std::fs::read_to_string(url_server_path(data_dir)) {
            if let Ok(addr) = addr.trim().parse::<std::net::SocketAddr>() {
                if let Ok(mut stream) =
                    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200))
                {
                    if std::io::Write::write_all(&mut stream, url.as_bytes()).is_ok() {
                        let _ = stream.shutdown(std::net::Shutdown::Write);
                        // Hold the foreground-activation token until the running instance brings
                        // its window forward and acknowledges.
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
                        let mut ack = [0u8; 1];
                        let _ = std::io::Read::read(&mut stream, &mut ack);
                        return true;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Cooldown guard preventing an infinite relaunch loop if WebView2's browser process
/// crashes repeatedly right after startup.
fn should_relaunch_after_browser_crash(
    marker_path: &std::path::Path,
    now_ms: i64,
    cooldown_ms: i64,
) -> bool {
    if let Ok(raw) = std::fs::read_to_string(marker_path) {
        if let Ok(prev_ms) = raw.trim().parse::<i64>() {
            if now_ms >= prev_ms && now_ms.saturating_sub(prev_ms) < cooldown_ms {
                return false;
            }
        }
    }
    let _ = std::fs::write(marker_path, now_ms.to_string());
    true
}

/// Relaunch Ventus in a fresh process, then let the caller exit this one. Used when a
/// setting changes a WebView2 environment browser-arg (DoH, third-party-cookie blocking)
/// that can only take effect in a newly created environment — and, because the chrome UI
/// shares the single environment, that means a whole-process restart. The new instance
/// waits for this PID to fully exit (releasing the profile lock) via `--wait-for-pid`
/// before claiming the profile, and `--restore-session` reopens the saved tabs.
fn relaunch_self(restore_session: bool) {
    let Ok(exe) = std::env::current_exe() else {
        tracing::error!("relaunch_self: current_exe() failed; cannot restart");
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--wait-for-pid")
        .arg(std::process::id().to_string());
    if restore_session {
        cmd.arg("--restore-session");
    }
    if let Err(e) = cmd.spawn() {
        tracing::error!("relaunch_self: failed to spawn new instance: {}", e);
    }
}

#[cfg(windows)]
fn wait_for_relaunch_parent(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    if pid == std::process::id() {
        return;
    }

    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
    match handle {
        Ok(h) if !h.is_invalid() => {
            unsafe {
                let _ = WaitForSingleObject(h, 8_000);
                let _ = CloseHandle(h);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        _ => std::thread::sleep(Duration::from_millis(1_000)),
    }
}

#[cfg(not(windows))]
fn wait_for_relaunch_parent(pid: Option<u32>) {
    if pid.is_some() {
        std::thread::sleep(Duration::from_millis(1_000));
    }
}

#[cfg(windows)]
fn attach_fullscreen_handler(wv: &WebView, proxy: tao::event_loop::EventLoopProxy<AppEvent>) {
    use webview2_com::{
        ContainsFullScreenElementChangedEventHandler,
        Microsoft::Web::WebView2::Win32::ICoreWebView2,
    };

    let controller = wv.controller();
    let webview: ICoreWebView2 = unsafe {
        match controller.CoreWebView2() {
            Ok(wv) => wv,
            Err(_) => return,
        }
    };

    let handler =
        ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _args| {
            let Some(sender) = sender else {
                return Ok(());
            };
            unsafe {
                let mut active = Default::default();
                let _ = sender.ContainsFullScreenElement(&mut active);
                let active: bool = active.as_bool();
                let _ =
                    proxy.send_event(AppEvent::Chrome(ChromeCommand::ContentFullscreenChange {
                        active,
                    }));
            }
            Ok(())
        }));

    let mut token = Default::default();
    unsafe {
        let _ = webview.add_ContainsFullScreenElementChanged(&handler, &mut token);
    }
}

/// Subscribe to WebView2's native `IsDocumentPlayingAudio` signal for a content tab.
///
/// This is computed by the browser process, so — unlike the JS `tab_audio_state`
/// heartbeat which runs on a `setInterval` that Chromium throttles in hidden tabs — it
/// stays accurate while a tab is backgrounded. It is the authoritative keep-alive signal
/// that stops a tab playing audio (e.g. a YouTube livestream left in another tab) from
/// being suspended by the idle-tab sleeper. Requires `ICoreWebView2_8` (Edge 87+); on
/// older runtimes the cast fails and we fall back to the JS signal + grace window.
#[cfg(windows)]
fn attach_audio_playing_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
) {
    use webview2_com::IsDocumentPlayingAudioChangedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_8};
    use wv2core::Interface;

    let controller = wv.controller();
    let core: ICoreWebView2 = match unsafe { controller.CoreWebView2() } {
        Ok(c) => c,
        Err(_) => return,
    };
    let core8 = match core.cast::<ICoreWebView2_8>() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(target: "ventus::media", tab = %tab_id, error = %e, "audio keep-alive OFF: ICoreWebView2_8 cast failed (runtime too old)");
            return;
        }
    };

    // Emit the current state once so a tab already producing audio when the handler attaches
    // (e.g. after a deferred wake/rebuild) is registered as media-active right away.
    unsafe {
        let mut playing = Default::default();
        if core8.IsDocumentPlayingAudio(&mut playing).is_ok() {
            let _ = proxy.send_event(AppEvent::ContentAudioPlaying {
                tab_id: tab_id.clone(),
                playing: playing.as_bool(),
            });
        }
    }

    let handler_tab = tab_id.clone();
    let handler =
        IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |sender, _args| {
            if let Some(sender) = sender {
                if let Ok(core8) = sender.cast::<ICoreWebView2_8>() {
                    unsafe {
                        let mut playing = Default::default();
                        if core8.IsDocumentPlayingAudio(&mut playing).is_ok() {
                            tracing::debug!(target: "ventus::media", tab = %handler_tab, playing = playing.as_bool(), "native audio changed event fired");
                            let _ = proxy.send_event(AppEvent::ContentAudioPlaying {
                                tab_id: handler_tab.clone(),
                                playing: playing.as_bool(),
                            });
                        }
                    }
                }
            }
            Ok(())
        }));

    let mut token = Default::default();
    let added = unsafe { core8.add_IsDocumentPlayingAudioChanged(&handler, &mut token) };
    match added {
        Ok(_) => tracing::info!(target: "ventus::media", tab = %tab_id, "audio keep-alive handler attached"),
        Err(e) => tracing::warn!(target: "ventus::media", tab = %tab_id, error = %e, "audio keep-alive OFF: add_IsDocumentPlayingAudioChanged failed"),
    }
}

/// Live browser-process check of `ICoreWebView2_8::IsDocumentPlayingAudio`.
/// Returns `Some(playing)` on success or `None` if the interface/call is unavailable, so
/// callers can resync both `false -> true` and `true -> false` without clobbering state on COM error.
#[cfg(windows)]
fn webview_is_playing_audio(wv: &WebView) -> Option<bool> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2_8};
    use wv2core::Interface;

    let controller = wv.controller();
    let core: ICoreWebView2 = unsafe { controller.CoreWebView2() }.ok()?;
    let core8 = core.cast::<ICoreWebView2_8>().ok()?;
    let mut playing = Default::default();
    unsafe { core8.IsDocumentPlayingAudio(&mut playing).ok()? };
    Some(playing.as_bool())
}

#[cfg(not(windows))]
fn webview_is_playing_audio(_wv: &WebView) -> Option<bool> {
    None
}

/// Isolated cookie-save Tokio task.
///
/// Owns the long-lived write connection to `cookie_store.db`.  Receives
/// batches of `CookieRecord`s from the main event loop through `rx` and
/// writes them to SQLite.  Running in a dedicated async task means the save
/// logic is completely independent of the main browser event loop — even if
/// the event loop is blocked or panics, cookies already queued in the channel
/// will still be flushed when the Tokio runtime unwinds.
async fn run_cookie_save_task(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Vec<cookie_store::CookieRecord>>,
    data_dir: std::path::PathBuf,
) {
    // Run SQLite cookie backup writes on a blocking thread so they never stall Tokio's async
    // worker pool, and coalesce bursts of queued snapshots to the newest snapshot.
    let _ = tokio::task::spawn_blocking(move || {
        let conn = match cookie_store::open(&data_dir) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("cookie_store save task: failed to open DB: {}", e);
                return;
            }
        };
        tracing::info!(
            target: "ventus::profile",
            stored = cookie_store::count(&conn),
            "[PROFILE] cookie backup task running"
        );
        while let Some(mut cookies) = rx.blocking_recv() {
            while let Ok(newer) = rx.try_recv() {
                cookies = newer;
            }
            if let Err(e) = cookie_store::save(&conn, &cookies) {
                tracing::error!(
                    target: "ventus::autolog",
                    error = %e,
                    "cookie_store: backup save failed — logins will not survive a profile reset"
                );
            } else {
                tracing::info!(
                    target: "ventus::profile",
                    snapshot = cookies.len(),
                    stored = cookie_store::count(&conn),
                    "[PROFILE] cookie backup saved"
                );
            }
            // Purge stale entries as part of each save cycle.
            if let Ok(n) = cookie_store::purge_expired(&conn) {
                if n > 0 {
                    tracing::debug!("cookie_store: purged {} expired cookies", n);
                }
            }
        }
        tracing::debug!("cookie_store save task: channel closed, exiting");
    })
    .await;
}

fn descendant_webview2_pids(root_pid: u32, procs: &[(u32, u32, bool)]) -> Vec<u32> {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut webview: HashSet<u32> = HashSet::new();
    for &(pid, parent_pid, is_wv) in procs {
        if is_wv {
            webview.insert(pid);
        }
        kids.entry(parent_pid).or_default().push(pid);
    }
    let mut targets = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut stack = vec![root_pid];
    while let Some(pid) = stack.pop() {
        let Some(children) = kids.get(&pid) else {
            continue;
        };
        for &child in children {
            if !seen.insert(child) || !webview.contains(&child) {
                continue;
            }
            targets.push(child);
            stack.push(child);
        }
    }
    targets
}

fn count_orphan_webview2_in_tree(
    old_pid: Option<u32>,
    procs: &[(u32, u32, bool)],
) -> (usize, usize) {
    let system_total = procs.iter().filter(|(_, _, is_wv)| *is_wv).count();
    let orphans = old_pid
        .map(|pid| descendant_webview2_pids(pid, procs).len())
        .unwrap_or(0);
    (orphans, system_total)
}

#[cfg(windows)]
fn snapshot_webview2_processes() -> Vec<(u32, u32, bool)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut procs = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return procs;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            procs.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                name.eq_ignore_ascii_case("msedgewebview2.exe"),
            ));
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    procs
}

#[cfg(windows)]
fn count_msedgewebview2_snapshot(old_pid: Option<u32>) -> (usize, usize) {
    let procs = snapshot_webview2_processes();
    let dead_old_pid = old_pid.filter(|&pid| !process_running(pid));
    count_orphan_webview2_in_tree(dead_old_pid, &procs)
}

#[cfg(not(windows))]
#[allow(dead_code)]
fn count_msedgewebview2_snapshot(_old_pid: Option<u32>) -> (usize, usize) {
    (0, 0)
}

fn wait_for_previous_instance(sentinel: &std::path::Path, profiles: &[&std::path::Path]) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };

        let old_pid: Option<u32> = std::fs::read_to_string(sentinel)
            .ok()
            .and_then(|s| s.trim().parse().ok());

        if profiles
            .iter()
            .all(|profile_root| webview_profile_lock_released(profile_root))
        {
            return;
        }

        if let Some(pid) = old_pid {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
            match handle {
                Ok(h) if !h.is_invalid() => {
                    tracing::debug!("waiting for previous Ventus PID {} to exit", pid);
                    let result = unsafe { WaitForSingleObject(h, 8_000) };
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    if result != WAIT_OBJECT_0 {
                        tracing::warn!(
                            "previous instance (PID {}) did not exit within 8 s; waiting for profile release anyway",
                            pid
                        );
                    }
                    let _ = wait_for_webview_profiles_released(
                        profiles,
                        WEBVIEW_PROFILE_RELEASE_TIMEOUT,
                    );
                    return;
                }
                _ => {
                    tracing::debug!("previous Ventus instance already gone");
                    let _ = wait_for_webview_profiles_released(
                        profiles,
                        WEBVIEW_PROFILE_RELEASE_TIMEOUT,
                    );
                    return;
                }
            }
        }
        let _ = wait_for_webview_profiles_released(profiles, WEBVIEW_PROFILE_RELEASE_TIMEOUT);
    }
    #[cfg(not(windows))]
    {
        let _ = sentinel;
        let _ = profiles;
        std::thread::sleep(Duration::from_millis(800));
    }
}

/// Pump the Win32 message queue for up to `ms` milliseconds.
///
/// WebView2 COM callbacks (e.g. the `GetCookies` completion handler fired by
/// `trigger_save`) are posted as window messages to the UI thread.  If we drop
/// the WebView objects before those messages are dispatched the callbacks never
/// run and the final cookie snapshot is lost.  Draining the queue here gives
/// any in-flight callbacks a chance to execute while COM objects are still alive.
#[cfg(windows)]
fn drain_message_queue_ms(ms: u64) {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    while std::time::Instant::now() < deadline {
        let mut msg = MSG::default();
        // SAFETY: standard Win32 call; msg is fully initialised by PeekMessageW.
        let got = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) };
        if got.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        } else {
            // Queue is empty — short sleep so we don't busy-spin.
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

#[cfg(windows)]
fn process_running(pid: u32) -> bool {
    use windows::core::HRESULT;
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    let handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(handle) => handle,
        Err(err) => return err.code() != HRESULT::from_win32(ERROR_INVALID_PARAMETER.0),
    };
    if handle.is_invalid() {
        return false;
    }
    let result = unsafe { WaitForSingleObject(handle, 0) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    result != WAIT_OBJECT_0
}

#[cfg(windows)]
fn reap_orphan_webview2(sentinel: &std::path::Path) -> (usize, usize, usize) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    let Some(old_pid) = std::fs::read_to_string(sentinel)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return (0, 0, 0);
    };
    if process_running(old_pid) {
        return (0, 0, 0);
    }

    let procs = snapshot_webview2_processes();
    let system_total = procs.iter().filter(|(_, _, is_wv)| *is_wv).count();
    let targets = descendant_webview2_pids(old_pid, &procs);
    let found = targets.len();
    let mut killed = 0usize;
    for pid in targets {
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
                continue;
            };
            if !handle.is_invalid() && TerminateProcess(handle, 1).is_ok() {
                killed += 1;
            }
            let _ = CloseHandle(handle);
        }
    }
    (found, killed, system_total)
}

#[cfg(windows)]
fn cleanup_secondary_webview_profiles(data_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(pid) = name.strip_prefix("webview_data_window_") else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if process_running(pid) {
            continue;
        }
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

/// Extra windows (`--new-window`) run in their own process but share the main profile, and so
/// the main window's browser process. Each leaves `windows/<pid>` in the data dir so the main
/// window knows that browser process is still in use when it closes or starts.
fn register_secondary_window(data_dir: &std::path::Path) {
    let dir = data_dir.join("windows");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(std::process::id().to_string()), b"");
}

/// Other Ventus windows still running on this profile. Markers of closed windows are removed.
// ponytail: trusts the PID, so a reused PID reads as a live window until it exits.
#[cfg(windows)]
fn live_secondary_windows(data_dir: &std::path::Path) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(data_dir.join("windows")) else {
        return Vec::new();
    };
    let me = std::process::id();
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_string_lossy().parse::<u32>().ok()?;
            if pid == me {
                return None;
            }
            if process_running(pid) {
                return Some(pid);
            }
            let _ = std::fs::remove_file(entry.path());
            None
        })
        .collect()
}

#[cfg(not(windows))]
fn live_secondary_windows(_data_dir: &std::path::Path) -> Vec<u32> {
    Vec::new()
}

/// Closes the other windows the way their X button does, then waits for them to exit. Needed
/// before a restart that changes the browser args: WebView2 refuses a profile whose running
/// browser process was started with different args.
#[cfg(windows)]
fn close_secondary_windows(data_dir: &std::path::Path) {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };

    let pids = live_secondary_windows(data_dir);
    if pids.is_empty() {
        return;
    }
    unsafe extern "system" fn post_close(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let pids = &*(lparam.0 as *const Vec<u32>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        BOOL(1)
    }
    tracing::info!(target: "ventus::window", count = pids.len(), "closing other windows before restart");
    unsafe {
        let _ = EnumWindows(Some(post_close), LPARAM(&pids as *const Vec<u32> as isize));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && pids.iter().any(|&pid| process_running(pid)) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(not(windows))]
fn close_secondary_windows(_data_dir: &std::path::Path) {}

#[cfg(windows)]
fn webview_profile_lock_paths(profile_root: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![
        profile_root.join("EBWebView").join("lockfile"),
        profile_root.join("EBWebView").join("LOCK"),
        profile_root.join("EBWebView").join("Default").join("LOCK"),
        profile_root
            .join("EBWebView")
            .join("Default")
            .join("Local Storage")
            .join("leveldb")
            .join("LOCK"),
        profile_root
            .join("EBWebView")
            .join("Default")
            .join("Session Storage")
            .join("LOCK"),
    ]
}

#[cfg(windows)]
fn webview_profile_lock_released(profile_root: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;

    webview_profile_lock_paths(profile_root)
        .into_iter()
        .filter(|lock_path| lock_path.exists())
        .all(|lock_path| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(lock_path)
                .is_ok()
        })
}

#[cfg(windows)]
fn wait_for_webview_profiles_released(
    profile_roots: &[&std::path::Path],
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if profile_roots
            .iter()
            .all(|profile_root| webview_profile_lock_released(profile_root))
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        drain_message_queue_ms(WEBVIEW_PROFILE_RELEASE_POLL);
    }
}

#[cfg(windows)]
fn close_chrome_controller(chrome: &WebView) {
    unsafe {
        let _ = chrome.controller().Close();
    }
}
#[cfg(not(windows))]
fn close_chrome_controller(_chrome: &WebView) {}

fn shutdown_webview2(
    crash_sentinel: Option<&std::path::Path>,
    profile_roots: &[&std::path::Path],
    content_views: &mut HashMap<String, WebView>,
    content_hwnds: &mut HashMap<String, isize>,
    app_panel_views: &mut HashMap<String, WebView>,
    content_web_context: &mut Option<wry::WebContext>,
    incognito_web_context: &mut Option<wry::WebContext>,
) {
    #[cfg(windows)]
    {
        // Parked views and open deferrals hold the profile just like live tabs do.
        cancel_downloads(|_| true);
        PARKED_VIEWS.with(|m| m.borrow_mut().clear());
        DOWNLOAD_OPS.with(|m| m.borrow_mut().clear());
    }
    #[cfg(windows)]
    let t0 = Instant::now();
    #[cfg(windows)]
    let view_count = content_views.len();
    #[cfg(windows)]
    drain_message_queue_ms(300);
    content_views.clear();
    content_hwnds.clear();
    app_panel_views.clear();
    drop(content_web_context.take());
    drop(incognito_web_context.take());
    #[cfg(windows)]
    let wait_start = Instant::now();
    // Another window still runs on this profile's browser process, so it never frees up: a
    // wait would only stall the close and leave a false crash marker.
    #[cfg(windows)]
    let shared = crash_sentinel
        .and_then(|sentinel| sentinel.parent())
        .is_some_and(|data_dir| !live_secondary_windows(data_dir).is_empty());
    #[cfg(windows)]
    let free = if shared {
        true
    } else if crash_sentinel.is_some() {
        wait_for_webview_profiles_released(profile_roots, WEBVIEW_PROFILE_RELEASE_TIMEOUT)
    } else {
        true
    };
    #[cfg(windows)]
    tracing::info!(
        target: "ventus::shutdown",
        views = view_count,
        profile_wait_ms = wait_start.elapsed().as_millis() as u64,
        total_ms = t0.elapsed().as_millis() as u64,
        profile_freed = free,
        "shutdown_webview2 complete"
    );
    #[cfg(not(windows))]
    let free = {
        let _ = profile_roots;
        std::thread::sleep(Duration::from_millis(800));
        true
    };
    if let Some(sentinel) = crash_sentinel {
        if free {
            let _ = std::fs::remove_file(sentinel);
        } else {
            tracing::warn!(
                target: "ventus::shutdown",
                lock = %sentinel.display(),
                "WebView2 profile still busy after shutdown wait; keeping running lock for next launch"
            );
        }
    }
}

/// Ends the process after `shutdown_webview2`. `ControlFlow::Exit` can hang here: TAO waits for
/// an idle message that the shutdown pump may already have taken.
fn exit_now() -> ! {
    std::process::exit(0);
}

const INCOGNITO_DIR: &str = "incognito_session";

/// A profile folder for one Incognito session. Each session gets a new one: the browser process of
/// the last session can outlive its tabs, and must not hand its cookies or cache to the next.
fn new_incognito_dir(
    data_dir: &std::path::Path,
    settings: &config::AppSettings,
) -> std::path::PathBuf {
    let dir = data_dir.join(format!(
        "{INCOGNITO_DIR}_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let _ = std::fs::create_dir_all(&dir);
    encrypt_app_storage(&dir);
    #[cfg(windows)]
    sync_webview_secure_dns_prefs(&dir, settings);
    #[cfg(not(windows))]
    let _ = settings;
    dir
}

/// Incognito folders whose window is gone. Older versions named the main window's folder without a
/// process id, so only the main window may call that one dead.
fn dead_incognito_dirs(
    data_dir: &std::path::Path,
    main_window: bool,
    running: impl Fn(u32) -> bool,
) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(INCOGNITO_DIR)) else {
                return false;
            };
            let pid = rest.strip_prefix('_').and_then(|r| r.split('_').next());
            match pid.and_then(|pid| pid.parse().ok()) {
                Some(pid) => !running(pid),
                None => main_window || rest.contains(".trash"),
            }
        })
        .map(|entry| entry.path())
        .collect()
}

/// Deletes an Incognito profile as soon as its browser process lets go of it: until then the rename
/// fails and nothing is touched. Blocking.
fn remove_incognito_dir(dir: &std::path::Path, timeout: Duration) {
    let trash = dir.with_extension("trash");
    let deadline = Instant::now() + timeout;
    while std::fs::rename(dir, &trash).is_err() {
        if !dir.exists() || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&trash);
}

/// Moves Incognito to a new empty profile and deletes the old one in the background.
fn renew_incognito_profile(
    data_dir: &std::path::Path,
    settings: &config::AppSettings,
    dir: &mut std::path::PathBuf,
    context: &mut Option<wry::WebContext>,
    ubol: &mut UbolGate,
) {
    // A new generation, so late answers to old syncs are ignored.
    *ubol = UbolGate {
        generation: ubol.generation.wrapping_add(1),
        ..UbolGate::default()
    };
    drop(context.take());
    let old = std::mem::replace(dir, new_incognito_dir(data_dir, settings));
    *context = Some(wry::WebContext::new(Some(dir.clone())));
    // A download still running keeps the old profile in use. `wipe_incognito` gets that one.
    std::thread::spawn(move || remove_incognito_dir(&old, Duration::from_secs(30)));
}

/// Last step of every exit: nothing of this window's Incognito sessions stays on disk.
fn wipe_incognito(data_dir: &std::path::Path, state: &AppState) {
    for dl in state.downloads.downloads.iter().filter(|d| d.incognito) {
        dl.drop_unkept();
    }
    let me = std::process::id();
    for dir in dead_incognito_dirs(data_dir, false, |pid| pid != me) {
        remove_incognito_dir(&dir, Duration::from_secs(3));
    }
}

#[cfg(test)]
#[test]
fn only_dead_incognito_profiles_are_removed() {
    let root = std::env::temp_dir().join(format!("ventus-incognito-{}", uuid::Uuid::new_v4()));
    for name in [
        "incognito_session",
        "incognito_session.trash.5",
        "incognito_session.trash.6",
        "incognito_session_7",
        "incognito_session_7_100",
        "incognito_session_7_200.trash",
        "incognito_session_8_100",
        "webview_data",
    ] {
        std::fs::create_dir_all(root.join(name).join("EBWebView")).unwrap();
    }
    let names = |main_window| {
        let mut names: Vec<String> = dead_incognito_dirs(&root, main_window, |pid| pid == 8)
            .iter()
            .map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let dead = [
        "incognito_session.trash.5",
        "incognito_session.trash.6",
        "incognito_session_7",
        "incognito_session_7_100",
        "incognito_session_7_200.trash",
    ];
    assert_eq!(names(false), dead);
    assert_eq!(names(true)[0], "incognito_session");
    assert_eq!(names(true)[1..], dead);

    for dir in dead_incognito_dirs(&root, true, |pid| pid == 8) {
        remove_incognito_dir(&dir, Duration::ZERO);
    }
    let mut left: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name()).collect();
    left.sort();
    assert_eq!(left, ["incognito_session_8_100", "webview_data"]);

    // A profile still in use is left whole, never half deleted.
    #[cfg(windows)]
    {
        let dir = root.join("incognito_session_8_100");
        let file = std::fs::File::create(dir.join("EBWebView").join("lock")).unwrap();
        std::fs::write(dir.join("Cookies"), "x").unwrap();
        remove_incognito_dir(&dir, Duration::ZERO);
        assert!(dir.join("Cookies").exists());
        drop(file);
        remove_incognito_dir(&dir, Duration::ZERO);
        assert!(!dir.exists());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
fn process_failed_reason_label(
    reason: webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_REASON,
) -> &'static str {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED,
        COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED,
        COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY,
        COREWEBVIEW2_PROCESS_FAILED_REASON_PROFILE_DELETED,
        COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED,
        COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE,
    };
    if reason == COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED {
        "crashed"
    } else if reason == COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED {
        "launch_failed"
    } else if reason == COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY {
        "out_of_memory"
    } else if reason == COREWEBVIEW2_PROCESS_FAILED_REASON_PROFILE_DELETED {
        "profile_deleted"
    } else if reason == COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED {
        "terminated"
    } else if reason == COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE {
        "unresponsive"
    } else {
        "unexpected"
    }
}

/// Reload the embedded chrome HTML into `chrome` after a chrome renderer crash (`kind=1`).
/// Uses WebView2's `NavigateToString` on Windows because `chrome` was loaded via `with_html`.
#[cfg(windows)]
fn reload_chrome_html(chrome: &WebView) -> bool {
    let Ok(core) = (unsafe { chrome.controller().CoreWebView2() }) else {
        return false;
    };
    let html = chrome_html();
    let (ptr, _wide) = pcwstr(&html);
    unsafe { core.NavigateToString(ptr).is_ok() }
}

#[cfg(not(windows))]
fn reload_chrome_html(chrome: &WebView) -> bool {
    chrome.reload().is_ok()
}

fn attach_process_failed_handler(
    wv: &WebView,
    proxy: tao::event_loop::EventLoopProxy<AppEvent>,
    tab_id: String,
    incognito: bool,
) {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2, ICoreWebView2ProcessFailedEventArgs2,
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_REASON,
        },
        ProcessFailedEventHandler,
    };
    use wv2core::{Interface, PWSTR};

    let controller = wv.controller();
    let webview: ICoreWebView2 = unsafe {
        match controller.CoreWebView2() {
            Ok(wv) => wv,
            Err(_) => return,
        }
    };

    let handler = ProcessFailedEventHandler::create(Box::new(move |sender, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED;
        let mut reason = COREWEBVIEW2_PROCESS_FAILED_REASON(-1);
        let mut exit_code = 0i32;
        let mut description = String::new();
        unsafe {
            let _ = args.ProcessFailedKind(&mut kind);
            if let Ok(args2) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
                let _ = args2.Reason(&mut reason);
                let _ = args2.ExitCode(&mut exit_code);
                let mut desc_ptr = PWSTR::null();
                if args2.ProcessDescription(&mut desc_ptr).is_ok() {
                    description = take_pwstr(desc_ptr);
                }
            }
        }
        tracing::warn!(
            target: "ventus::content",
            tab = %tab_id,
            kind = kind.0,
            reason = process_failed_reason_label(reason),
            exit_code,
            process = %description,
            "WebView2 ProcessFailed"
        );
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
            // The tab reports this too, and Incognito recovers once per report.
            if tab_id != UBOL_COUNTER_INCOGNITO_ID {
                let _ = proxy.send_event(AppEvent::BrowserProcessExited {
                    exit_code,
                    incognito,
                });
            }
        } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
            || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
        {
            let _ = proxy.send_event(AppEvent::ContentProcessFailed {
                tab_id: tab_id.clone(),
                fatal: kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
            });
        } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED
            && description == "Network Service"
        {
            let _ = proxy.send_event(AppEvent::NetworkServiceExited { incognito });
            let script = format!(
                "window.__neuraReportLostFiles?.({})",
                chrono::Utc::now().timestamp_millis()
            );
            if let Some(core) = sender {
                let _ = run_in_core(&core, &script, false, |_| {});
            }
        }
        Ok(())
    }));

    let mut token = Default::default();
    unsafe {
        let _ = webview.add_ProcessFailed(&handler, &mut token);
    }
}

#[cfg(test)]
mod browser_crash_recovery_tests {
    use super::{count_orphan_webview2_in_tree, should_relaunch_after_browser_crash};

    #[test]
    fn browser_crash_relaunch_enforces_cooldown() {
        let marker = std::env::temp_dir().join(format!(
            "ventus-crash-cooldown-{}.txt",
            uuid::Uuid::new_v4()
        ));
        assert!(should_relaunch_after_browser_crash(&marker, 100_000, 30_000));
        assert!(!should_relaunch_after_browser_crash(&marker, 110_000, 30_000));
        assert!(should_relaunch_after_browser_crash(&marker, 130_000, 30_000));
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn orphan_webview2_counter_ignores_unrelated_system_processes() {
        // (pid, parent_pid, is_msedgewebview2)
        let procs = vec![
            (100, 1, false),   // unrelated host (e.g. Widgets/Teams)
            (101, 100, true),  // system webview2
            (102, 101, true),  // system webview2 child
            (200, 1, false),   // current Ventus
            (201, 200, true),  // current Ventus webview2
            (301, 999, true),  // dead old Ventus (pid 999) direct child
            (302, 301, true),  // dead old Ventus grandchild
            (303, 302, true),  // dead old Ventus great-grandchild
        ];
        // Clean startup (no previous dead pid): 0 Ventus orphans, 6 system total.
        assert_eq!(count_orphan_webview2_in_tree(None, &procs), (0, 6));
        // Unclean startup with dead previous pid 999: 3 Ventus orphans, 6 system total.
        assert_eq!(count_orphan_webview2_in_tree(Some(999), &procs), (3, 6));
        // If old pid had no leftover webview2s: 0 orphans, 6 system total.
        assert_eq!(count_orphan_webview2_in_tree(Some(888), &procs), (0, 6));
    }
}
