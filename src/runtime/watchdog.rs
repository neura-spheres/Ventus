use std::sync::atomic::AtomicU32;

const WATCHDOG_POLL_INTERVAL: Duration = Duration::from_millis(500);
const WATCHDOG_THRESHOLDS_MS: &[u64] = &[3_000, 8_000, 15_000, 30_000];
const MAX_HANG_LOG_BYTES: u64 = 1024 * 1024;

#[derive(Default, Clone, Copy)]
struct WatchdogInner {
    outer: &'static str,
    inner: Option<&'static str>,
    entered_at_ms: u64,
    exited_at_ms: u64,
    incident_seq: u64,
    active_views: usize,
    in_flight_blur: usize,
    pending_popups: usize,
    ubol_running: bool,
}

struct WatchdogState {
    epoch: Instant,
    depth: AtomicU32,
    paused: AtomicU32,
    shutdown: AtomicBool,
    inner: Mutex<WatchdogInner>,
}

impl WatchdogState {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            depth: AtomicU32::new(0),
            paused: AtomicU32::new(0),
            shutdown: AtomicBool::new(false),
            inner: Mutex::new(WatchdogInner::default()),
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn enter(self: &Arc<Self>, label: &'static str) -> WatchdogGuard {
        let now = self.now_ms();
        let prev_depth = self.depth.load(Ordering::Relaxed);
        let prev_inner = if let Ok(mut guard) = self.inner.lock() {
            if prev_depth == 0 {
                guard.outer = label;
                guard.inner = None;
                guard.entered_at_ms = now;
                guard.incident_seq = guard.incident_seq.wrapping_add(1).max(1);
                None
            } else {
                guard.inner.replace(label)
            }
        } else {
            None
        };
        // Publish depth AFTER inner metadata is written so the watchdog thread
        // (reading depth with Acquire) never observes a stale entered_at_ms/label.
        self.depth.fetch_add(1, Ordering::Release);
        WatchdogGuard {
            state: Some(Arc::clone(self)),
            prev_inner,
        }
    }

    fn leave(&self, prev_inner: Option<&'static str>) {
        let now = self.now_ms();
        let prev_depth = self.depth.fetch_sub(1, Ordering::AcqRel);
        if let Ok(mut guard) = self.inner.lock() {
            if prev_depth <= 1 {
                guard.inner = None;
                guard.exited_at_ms = now;
            } else {
                guard.inner = prev_inner;
            }
        }
    }

    fn pause(self: &Arc<Self>) -> WatchdogPauseGuard {
        self.paused.fetch_add(1, Ordering::AcqRel);
        WatchdogPauseGuard {
            state: Some(Arc::clone(self)),
        }
    }

    fn resume(&self) {
        let prev = self.paused.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 && self.depth.load(Ordering::Acquire) > 0 {
            let now = self.now_ms();
            if let Ok(mut guard) = self.inner.lock() {
                guard.entered_at_ms = now;
            }
        }
    }
}

struct WatchdogGuard {
    state: Option<Arc<WatchdogState>>,
    prev_inner: Option<&'static str>,
}

impl Drop for WatchdogGuard {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            state.leave(self.prev_inner);
        }
    }
}

pub(crate) struct WatchdogPauseGuard {
    state: Option<Arc<WatchdogState>>,
}

impl Drop for WatchdogPauseGuard {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            state.resume();
        }
    }
}

static GLOBAL_WATCHDOG: std::sync::OnceLock<Arc<WatchdogState>> = std::sync::OnceLock::new();

fn enter_global_watchdog(label: &'static str) -> WatchdogGuard {
    match GLOBAL_WATCHDOG.get() {
        Some(state) => state.enter(label),
        None => WatchdogGuard {
            state: None,
            prev_inner: None,
        },
    }
}

/// Temporarily suspends freeze detection during intentional OS modal loops
/// (window drags, native file/message dialogs) and resets the timer on resume.
pub(crate) fn pause_watchdog() -> WatchdogPauseGuard {
    match GLOBAL_WATCHDOG.get() {
        Some(state) => state.pause(),
        None => WatchdogPauseGuard { state: None },
    }
}

struct MainThreadWatchdog {
    state: Arc<WatchdogState>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MainThreadWatchdog {
    fn spawn(
        hang_log_path: std::path::PathBuf,
        poll_interval: Duration,
        thresholds_ms: &'static [u64],
    ) -> Self {
        let state = Arc::new(WatchdogState::new());
        let bg_state = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("ventus-watchdog".into())
            .spawn(move || {
                run_watchdog_loop(bg_state, hang_log_path, poll_interval, thresholds_ms);
            })
            .ok();
        Self { state, thread }
    }

    fn register_global(&self) {
        let _ = GLOBAL_WATCHDOG.set(Arc::clone(&self.state));
    }

    fn enter(&self, label: &'static str) -> WatchdogGuard {
        self.state.enter(label)
    }

    #[cfg(test)]
    fn pause(&self) -> WatchdogPauseGuard {
        self.state.pause()
    }

    fn set_counters(
        &self,
        active_views: usize,
        in_flight_blur: usize,
        pending_popups: usize,
        ubol_running: bool,
    ) {
        if let Ok(mut guard) = self.inner_lock() {
            guard.active_views = active_views;
            guard.in_flight_blur = in_flight_blur;
            guard.pending_popups = pending_popups;
            guard.ubol_running = ubol_running;
        }
    }

    fn inner_lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, WatchdogInner>> {
        self.state.inner.lock()
    }

    fn shutdown(&mut self) {
        self.state.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

impl Drop for MainThreadWatchdog {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn append_hang_log_line(path: &std::path::Path, body: &str) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::metadata(path)
        .map(|m| m.len() >= MAX_HANG_LOG_BYTES)
        .unwrap_or(false)
    {
        let rotated = path.with_extension("log.1");
        let _ = std::fs::rename(path, rotated);
    }
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{ts} {body}");
        let _ = file.flush();
    }
}

fn emit_recovery(
    path: &std::path::Path,
    handler: &'static str,
    entered_ms: u64,
    exited_ms: u64,
    now_ms: u64,
) {
    let end_ms = if exited_ms >= entered_ms {
        exited_ms
    } else {
        now_ms
    };
    let total_ms = end_ms.saturating_sub(entered_ms);
    let body = format!("[WATCHDOG_RECOVERED] handler={handler} total_blocked_ms={total_ms}");
    append_hang_log_line(path, &body);
    tracing::warn!(target: "ventus::watchdog", "{body}");
}

fn run_watchdog_loop(
    state: Arc<WatchdogState>,
    hang_log_path: std::path::PathBuf,
    poll_interval: Duration,
    thresholds_ms: &'static [u64],
) {
    let mut alerted_seq = 0u64;
    let mut next_tier = 0usize;
    let mut alerted_outer: &'static str = "unknown";
    let mut alerted_entered_ms = 0u64;

    while !state.shutdown.load(Ordering::Acquire) {
        std::thread::park_timeout(poll_interval);
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }
        if state.paused.load(Ordering::Acquire) > 0 {
            continue;
        }
        let depth = state.depth.load(Ordering::Acquire);
        let Ok(snap) = state.inner.try_lock().map(|g| *g) else {
            continue;
        };
        let now_ms = state.now_ms();
        if depth > 0 {
            if snap.incident_seq != alerted_seq {
                if next_tier > 0 {
                    emit_recovery(
                        &hang_log_path,
                        alerted_outer,
                        alerted_entered_ms,
                        snap.exited_at_ms,
                        now_ms,
                    );
                }
                alerted_seq = snap.incident_seq;
                next_tier = 0;
            }
            let blocked_ms = now_ms.saturating_sub(snap.entered_at_ms);
            if next_tier < thresholds_ms.len() && blocked_ms >= thresholds_ms[next_tier] {
                let outer = if snap.outer.is_empty() {
                    "unknown"
                } else {
                    snap.outer
                };
                let nested = snap.inner.unwrap_or("none");
                let (free_mb, commit_mb) = memory_status_mb();
                let body = format!(
                    "[WATCHDOG_HANG] blocked_ms={blocked_ms} handler={outer} nested={nested} depth={depth} active_views={} in_flight_blur={} pending_popups={} ubol_running={} free_mb={free_mb} commit_mb={commit_mb}",
                    snap.active_views,
                    snap.in_flight_blur,
                    snap.pending_popups,
                    snap.ubol_running,
                );
                append_hang_log_line(&hang_log_path, &body);
                tracing::error!(target: "ventus::watchdog", "{body}");
                alerted_outer = outer;
                alerted_entered_ms = snap.entered_at_ms;
                next_tier += 1;
            }
        } else if next_tier > 0 {
            emit_recovery(
                &hang_log_path,
                alerted_outer,
                alerted_entered_ms,
                snap.exited_at_ms,
                now_ms,
            );
            alerted_seq = 0;
            next_tier = 0;
        }
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::*;

    #[test]
    fn watchdog_ignores_idle_event_loop() {
        let path = std::env::temp_dir().join(format!(
            "ventus-watchdog-idle-{}.log",
            uuid::Uuid::new_v4()
        ));
        let wd = MainThreadWatchdog::spawn(path.clone(), Duration::from_millis(10), &[30, 80]);
        std::thread::sleep(Duration::from_millis(90));
        drop(wd);
        assert!(
            !path.exists(),
            "idle event loop must never write a hang alert"
        );
    }

    #[test]
    fn watchdog_detects_blocked_handler_before_drop_and_flushes_to_disk() {
        let path = std::env::temp_dir().join(format!(
            "ventus-watchdog-hang-{}.log",
            uuid::Uuid::new_v4()
        ));
        let wd = MainThreadWatchdog::spawn(path.clone(), Duration::from_millis(10), &[30, 120]);
        wd.set_counters(4, 1, 2, true);
        let guard = wd.enter("create_popup_window");
        std::thread::sleep(Duration::from_millis(80));
        // Must ALREADY be flushed to disk while the handler is still blocked (before drop!).
        let contents = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            contents.contains("handler=create_popup_window"),
            "expected blocked handler in hang log, got: {contents:?}"
        );
        assert!(contents.contains("depth=1"), "expected depth=1: {contents:?}");
        assert!(
            contents.contains("active_views=4"),
            "expected active_views=4: {contents:?}"
        );
        assert!(
            contents.contains("in_flight_blur=1"),
            "expected in_flight_blur=1: {contents:?}"
        );
        assert!(
            contents.contains("pending_popups=2"),
            "expected pending_popups=2: {contents:?}"
        );
        assert!(
            contents.contains("ubol_running=true"),
            "expected ubol_running=true: {contents:?}"
        );
        drop(guard);
        std::thread::sleep(Duration::from_millis(35));
        drop(wd);
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            after.contains("RECOVERED"),
            "expected recovery entry after guard drop, got: {after:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn watchdog_captures_nested_reentrant_callback() {
        let path = std::env::temp_dir().join(format!(
            "ventus-watchdog-nested-{}.log",
            uuid::Uuid::new_v4()
        ));
        let wd = MainThreadWatchdog::spawn(path.clone(), Duration::from_millis(10), &[30, 120]);
        let outer = wd.enter("create_popup_window");
        let inner = wd.enter("com:capture_blur_cb");
        std::thread::sleep(Duration::from_millis(80));
        let contents = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            contents.contains("handler=create_popup_window"),
            "expected outer handler: {contents:?}"
        );
        assert!(
            contents.contains("nested=com:capture_blur_cb"),
            "expected nested handler: {contents:?}"
        );
        assert!(contents.contains("depth=2"), "expected depth=2: {contents:?}");
        drop(inner);
        drop(outer);
        drop(wd);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn watchdog_restores_nested_label_and_recovers_on_back_to_back_events() {
        let path = std::env::temp_dir().join(format!(
            "ventus-watchdog-b2b-{}.log",
            uuid::Uuid::new_v4()
        ));
        let wd = MainThreadWatchdog::spawn(path.clone(), Duration::from_millis(10), &[30, 200]);
        let outer = wd.enter("outer_evt");
        {
            let _inner = wd.enter("com:inner_done");
        }
        // Inner already returned; hang must attribute to outer_evt with nested=none.
        std::thread::sleep(Duration::from_millis(65));
        let mid = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            mid.contains("handler=outer_evt") && mid.contains("nested=none"),
            "stale nested label leaked after inner drop: {mid:?}"
        );
        // Back-to-back transition with zero idle gap must still record recovery for outer_evt.
        drop(outer);
        let _next = wd.enter("next_evt");
        std::thread::sleep(Duration::from_millis(25));
        drop(_next);
        drop(wd);
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            after.contains("[WATCHDOG_RECOVERED] handler=outer_evt"),
            "back-to-back event dropped WATCHDOG_RECOVERED: {after:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn watchdog_pause_suppresses_modal_hang_and_resets_timer() {
        let path = std::env::temp_dir().join(format!(
            "ventus-watchdog-pause-{}.log",
            uuid::Uuid::new_v4()
        ));
        let wd = MainThreadWatchdog::spawn(path.clone(), Duration::from_millis(10), &[35, 200]);
        let _outer = wd.enter("modal_dialog");
        let pause = wd.pause();
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !path.exists(),
            "paused watchdog must not log a hang during modal OS loop"
        );
        drop(pause);
        // Resuming resets the hang timer so immediate short work doesn't false-fire.
        std::thread::sleep(Duration::from_millis(15));
        assert!(
            !path.exists(),
            "resuming from pause must reset hang timer"
        );
        std::thread::sleep(Duration::from_millis(65));
        let contents = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            contents.contains("handler=modal_dialog"),
            "watchdog should resume detecting hangs after pause ends: {contents:?}"
        );
        drop(_outer);
        drop(wd);
        let _ = std::fs::remove_file(&path);
    }
}
