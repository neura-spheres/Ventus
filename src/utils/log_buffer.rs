use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::{format::Writer, FormatFields};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

const CAP: usize = 900;
const MAX_MSG: usize = 800;

#[derive(Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub ts: i64,
    pub level: String,
    pub target: String,
    pub message: String,
}

static BUFFER: OnceLock<Mutex<VecDeque<LogEntry>>> = OnceLock::new();
static AUTO_PENDING: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy)]
pub enum AutoLogKind {
    Error,
    Warning,
}

fn buffer() -> &'static Mutex<VecDeque<LogEntry>> {
    BUFFER.get_or_init(|| Mutex::new(VecDeque::with_capacity(CAP)))
}

pub fn snapshot(max: usize) -> Vec<LogEntry> {
    let buf = buffer().lock().unwrap_or_else(|e| e.into_inner());
    let start = buf.len().saturating_sub(max);
    buf.iter().skip(start).cloned().collect()
}

pub fn take_auto_pending() -> Option<AutoLogKind> {
    match AUTO_PENDING.swap(0, Ordering::Relaxed) {
        1 => Some(AutoLogKind::Error),
        2 => Some(AutoLogKind::Warning),
        _ => None,
    }
}

/// Tabs whose WebView runs in the Incognito profile: what they visit stays out of ventus.log and
/// out of this buffer, which crash reports upload.
static PRIVATE_TABS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

// shortcut: ids are never removed (a closed tab's id is a dead UUID); prune on close if this grows.
pub fn mark_private_tab(tab_id: &str) {
    let set = PRIVATE_TABS.get_or_init(Default::default);
    set.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(tab_id.to_string());
}

fn is_private_tab(tab_id: &str) -> bool {
    PRIVATE_TABS.get().is_some_and(|set| {
        set.lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(tab_id.trim_matches('"'))
    })
}

#[derive(Default)]
struct MsgVisitor {
    fields: Vec<(&'static str, String)>,
}

impl Visit for MsgVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields.push((field.name(), format!("{:?}", value)));
    }
}

impl MsgVisitor {
    /// `message name=value …`, with an Incognito tab's addresses replaced.
    fn line(self) -> String {
        let private = self
            .fields
            .iter()
            .any(|(name, value)| matches!(*name, "tab" | "owner") && is_private_tab(value));
        let mut message = String::new();
        let mut extra = String::new();
        for (name, value) in self.fields {
            let hide = private
                && (matches!(name, "host" | "origin" | "filename") || value.contains("://"));
            let value = if hide {
                "[incognito]".to_string()
            } else {
                value
            };
            if name == "message" {
                message = value;
                continue;
            }
            if !extra.is_empty() {
                extra.push(' ');
            }
            extra.push_str(&format!("{name}={value}"));
        }
        if !extra.is_empty() {
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(&extra);
        }
        message
    }
}

/// Field formatter for the console and ventus.log layers, so they hide Incognito tabs too.
pub struct PrivateFields;

impl<'w> FormatFields<'w> for PrivateFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'w>,
        fields: R,
    ) -> std::fmt::Result {
        let mut v = MsgVisitor::default();
        fields.record(&mut v);
        writer.write_str(&v.line())
    }
}

fn should_auto_report_error(target: &str) -> bool {
    target != "ventus::watchdog"
}

pub struct BufferLayer;

impl<S: Subscriber> Layer<S> for BufferLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut v = MsgVisitor::default();
        event.record(&mut v);
        let mut message = v.line();
        trim(&mut message, MAX_MSG);
        let level = *meta.level();
        if level == Level::ERROR && should_auto_report_error(meta.target()) {
            AUTO_PENDING.store(1, Ordering::Relaxed);
        } else if level == Level::WARN && dangerous_warning(meta.target(), &message) {
            let _ = AUTO_PENDING.compare_exchange(0, 2, Ordering::Relaxed, Ordering::Relaxed);
        }
        let entry = LogEntry {
            ts: chrono::Utc::now().timestamp_millis(),
            level: level.to_string(),
            target: meta.target().to_string(),
            message,
        };
        let mut buf = buffer().lock().unwrap_or_else(|e| e.into_inner());
        if buf.len() >= CAP {
            buf.pop_front();
        }
        buf.push_back(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::{dangerous_warning, should_auto_report_error};

    #[test]
    fn watchdog_errors_do_not_trigger_duplicate_auto_reports() {
        assert!(!should_auto_report_error("ventus::watchdog"));
        assert!(should_auto_report_error("ventus::autolog"));
    }

    #[test]
    fn webview2_process_crashes_are_reported() {
        assert!(dangerous_warning(
            "ventus::content",
            "webview2 processfailed kind=4 reason=\"crashed\" process=network service"
        ));
        assert!(dangerous_warning(
            "ventus::content",
            "content process failed"
        ));
    }

    #[test]
    fn ordinary_warnings_stay_quiet() {
        assert!(!dangerous_warning(
            "ventus::perf",
            "main-thread handler slow"
        ));
        assert!(!dangerous_warning("ventus::content", "tab went to sleep"));
    }
}

fn trim(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut n = max.min(text.len());
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    text.truncate(n);
}

fn dangerous_warning(target: &str, message: &str) -> bool {
    if target == "ventus::autolog" {
        return true;
    }
    let text = message.to_ascii_lowercase();
    if target == "ventus::content"
        && (text.contains("content process failed") || text.contains("webview2 processfailed"))
    {
        return true;
    }
    if target == "ventus::shutdown" && text.contains("profile still busy") {
        return true;
    }
    if target == "ventus::session"
        && (text.contains("stays black") || text.contains("last session may not restore"))
    {
        return true;
    }
    target == "ventus::startup" && text.contains("first content webview build failed")
}

#[cfg(test)]
mod private_tab_tests {
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::prelude::*;

    struct VecWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for VecWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn incognito_tabs_keep_their_addresses_out_of_logs() {
        super::mark_private_tab("tab-private-1");
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink = out.clone();
        let file = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .fmt_fields(super::PrivateFields)
            .with_writer(move || VecWriter(sink.clone()));
        let subscriber = tracing_subscriber::registry()
            .with(file)
            .with(super::BufferLayer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(tab = %"tab-private-1", url = %"https://secret.example/path", host = %"secret.example", "nav private");
            tracing::info!(owner = %"tab-private-1", filename = %"secret.example.zip", "download");
            tracing::info!(tab = %"tab-normal-1", url = %"https://public.example/path", "nav normal");
        });
        let file = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        let buffered: String = super::snapshot(super::CAP)
            .into_iter()
            .map(|e| e.message + "\n")
            .collect();
        for log in [file, buffered] {
            assert!(
                log.contains("nav private tab=tab-private-1 url=[incognito] host=[incognito]"),
                "{log}"
            );
            assert!(
                log.contains("nav normal tab=tab-normal-1 url=https://public.example/path"),
                "{log}"
            );
            assert!(!log.contains("secret.example"), "{log}");
        }
    }
}
