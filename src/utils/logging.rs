use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const LOG_QUEUE_CAPACITY: usize = 4096;

pub fn init() {
    // NOTE: the crate is `ventus`, so its log target is `ventus::*`. The old default only
    // enabled `neura_browser`, which silently suppressed every one of our own logs.
    let default_directive = if verbose_marker_present() {
        "ventus=trace,neura_browser=trace,wry=info,tao=info"
    } else {
        "ventus=debug,neura_browser=debug,wry=warn,tao=warn"
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_directive));

    // Mirror logs to a file in the data dir so they can be inspected even in release
    // builds (which have no console because of `windows_subsystem = "windows"`).
    // Path: %APPDATA%\neura\NeuraBrowser\data\ventus.log (rotated to ventus.log.1 at 5 MB).
    // Writes happen on a dedicated background thread so UI/event-loop threads never block on disk I/O.
    let path = log_file_path();
    let file_layer = RotatingFile::open(path.clone(), MAX_LOG_BYTES).map(|file| {
        let writer = AsyncLogMakeWriter::spawn(file);
        fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .fmt_fields(crate::utils::log_buffer::PrivateFields)
            .with_writer(writer)
    });

    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_target(true)
                .compact()
                .fmt_fields(crate::utils::log_buffer::PrivateFields),
        )
        .with(file_layer)
        .with(crate::utils::log_buffer::BufferLayer)
        .init();

    tracing::info!("log file: {}", path.display());
}

#[derive(Clone)]
struct AsyncLogMakeWriter {
    tx: SyncSender<Vec<u8>>,
}

impl AsyncLogMakeWriter {
    fn spawn(mut file: RotatingFile) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(LOG_QUEUE_CAPACITY);
        let _ = std::thread::Builder::new()
            .name("ventus-log-writer".into())
            .spawn(move || {
                while let Ok(chunk) = rx.recv() {
                    let _ = file.write_all(&chunk);
                    // Drain any immediately queued chunks before flushing once.
                    while let Ok(more) = rx.try_recv() {
                        let _ = file.write_all(&more);
                    }
                    let _ = file.flush();
                }
                let _ = file.flush();
            });
        Self { tx }
    }
}

struct AsyncLogLineWriter {
    tx: SyncSender<Vec<u8>>,
    buf: Vec<u8>,
}

impl Write for AsyncLogLineWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let chunk = std::mem::take(&mut self.buf);
            let _ = self.tx.try_send(chunk);
        }
        Ok(())
    }
}

impl Drop for AsyncLogLineWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

impl<'a> MakeWriter<'a> for AsyncLogMakeWriter {
    type Writer = AsyncLogLineWriter;

    fn make_writer(&'a self) -> Self::Writer {
        AsyncLogLineWriter {
            tx: self.tx.clone(),
            buf: Vec::with_capacity(256),
        }
    }
}

pub fn verbose_marker_path() -> PathBuf {
    crate::utils::platform::data_dir().join("dev_verbose")
}

fn verbose_marker_present() -> bool {
    verbose_marker_path().exists()
}

fn log_file_path() -> PathBuf {
    crate::utils::platform::data_dir().join("ventus.log")
}

fn backup_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

fn open_append(path: &Path) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

struct RotatingFile {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    written: u64,
    file: Option<std::fs::File>,
}

impl RotatingFile {
    fn open(path: PathBuf, max_bytes: u64) -> Option<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = open_append(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut rf = Self {
            backup_path: backup_path_for(&path),
            path,
            max_bytes,
            written,
            file: Some(file),
        };
        if rf.written >= max_bytes {
            rf.rotate();
        }
        Some(rf)
    }

    fn rotate(&mut self) {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
        // `rename` uses `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` on Windows, so an existing
        // `.1` backup is preserved if another process locks the active log file.
        let _ = std::fs::rename(&self.path, &self.backup_path);
        self.file = open_append(&self.path);
        // Reset counter even if rename failed (sharing violation) so we fall back to append and
        // only retry rotation after another `max_bytes`.
        self.written = 0;
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written > 0 && self.written.saturating_add(buf.len() as u64) > self.max_bytes {
            self.rotate();
        }
        if self.file.is_none() {
            if let Some(file) = open_append(&self.path) {
                self.written = file.metadata().map(|m| m.len()).unwrap_or(0);
                self.file = Some(file);
            }
        }
        let Some(file) = self.file.as_mut() else {
            return Ok(buf.len());
        };
        let n = file.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ventus-log-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn rotates_oversized_file_on_startup() {
        let path = temp_log_path("ventus.log");
        let backup = backup_path_for(&path);
        std::fs::write(&path, "0123456789abcdef").unwrap();

        let mut rf = RotatingFile::open(path.clone(), 16).unwrap();
        writeln!(rf, "fresh").unwrap();
        rf.flush().unwrap();

        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "0123456789abcdef"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh\n");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn rotates_during_writes_and_keeps_single_backup() {
        let path = temp_log_path("ventus.log");
        let backup = backup_path_for(&path);

        let mut rf = RotatingFile::open(path.clone(), 12).unwrap();
        rf.write_all(b"aaaa1111").unwrap();
        rf.write_all(b"bbbb2222").unwrap();
        rf.write_all(b"cccc3333").unwrap();
        rf.flush().unwrap();

        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "bbbb2222");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "cccc3333");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn oversized_single_write_succeeds_without_losing_data() {
        let path = temp_log_path("ventus.log");
        let backup = backup_path_for(&path);

        let mut rf = RotatingFile::open(path.clone(), 8).unwrap();
        rf.write_all(b"0123456789abcdef").unwrap();
        rf.flush().unwrap();

        assert!(!backup.exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "0123456789abcdef");

        rf.write_all(b"next").unwrap();
        rf.flush().unwrap();
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "0123456789abcdef"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "next");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn preserves_backup_and_recovers_when_rename_is_blocked() {
        let path = temp_log_path("ventus.log");
        let backup = backup_path_for(&path);
        std::fs::write(&backup, "previous-backup").unwrap();

        let mut rf = RotatingFile::open(path.clone(), 8).unwrap();
        rf.write_all(b"123456").unwrap();
        rf.flush().unwrap();

        // Hold an open handle without FILE_SHARE_DELETE so `rename(path, backup)` fails with
        // ERROR_SHARING_VIOLATION while append writes remain permitted.
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ_WRITE: u32 = 1 | 2;
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(&path)
            .unwrap();
        rf.write_all(b"7890").unwrap();
        rf.flush().unwrap();

        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "previous-backup");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1234567890");

        drop(_lock);
        // Simulate a transient reopen failure and confirm subsequent writes recover.
        rf.file = None;
        rf.write_all(b"ok").unwrap();
        rf.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1234567890ok");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
