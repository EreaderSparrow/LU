use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lu_core::now_unix_ms;

/// Hard `512 KiB` cap before rotating `lud.log` -> `lud.log.1`.
const MAX_LOG_FILE_BYTES: u64 = 512 * 1024;

pub struct RotatingLogger {
    log_path: PathBuf,
    backup_path: PathBuf,
    echo_stderr: bool,
    inner: Mutex<LoggerInner>,
}

struct LoggerInner {
    file: Option<File>,
    written_bytes: u64,
}

impl RotatingLogger {
    pub fn new(log_path: PathBuf, echo_stderr: bool) -> Self {
        let mut backup_os = log_path.as_os_str().to_os_string();
        backup_os.push(".1");
        let backup_path = PathBuf::from(backup_os);

        let (file, written_bytes) = open_append_log(&log_path);
        Self {
            log_path,
            backup_path,
            echo_stderr,
            inner: Mutex::new(LoggerInner {
                file,
                written_bytes,
            }),
        }
    }

    pub fn info(&self, target: &str, msg: &str) {
        self.write_entry("INFO", target, msg);
    }

    pub fn warn(&self, target: &str, msg: &str) {
        self.write_entry("WARN", target, msg);
    }

    fn write_entry(&self, level: &str, target: &str, msg: &str) {
        let ts_ms = now_unix_ms();
        let formatted = format!("[{ts_ms}] [{level:<5}] [{target}] {msg}\n");
        if self.echo_stderr {
            let _ = std::io::stderr().write_all(formatted.as_bytes());
        }

        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let add_len = u64::try_from(formatted.len()).unwrap_or(0);
        if guard.written_bytes.saturating_add(add_len) > MAX_LOG_FILE_BYTES {
            guard.file.take();
            let _ = fs::rename(&self.log_path, &self.backup_path);
            let (new_file, new_len) = open_append_log(&self.log_path);
            guard.file = new_file;
            guard.written_bytes = new_len;
        }

        if let Some(f) = guard.file.as_mut()
            && f.write_all(formatted.as_bytes()).is_ok()
        {
            guard.written_bytes = guard.written_bytes.saturating_add(add_len);
        }
    }
}

fn open_append_log(path: &Path) -> (Option<File>, u64) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .ok();
    let len = file
        .as_ref()
        .and_then(|f| f.metadata().ok())
        .map_or(0, |m| m.len());
    (file, len)
}
