//! File logger writing timestamped entries to `C:\ProgramData\ArwanDiskless\service.log`.

use arwan_shared::{DATA_DIR, LOG_FILE};
use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Ensures the data directory exists.
pub fn ensure_data_dir() -> Result<(), String> {
    let dir = Path::new(DATA_DIR);
    if !dir.exists() {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Gagal membuat direktori data {}: {}", DATA_DIR, e))?;
    }
    Ok(())
}

/// Appends a log line to `service.log` and optionally mirrors it to stdout.
pub fn log(level: &str, message: &str, echo_stdout: bool) {
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let line = format!("[{}] [{}] {}", ts, level, message);

    if echo_stdout {
        println!("{}", line);
    }

    let _guard = match LOG_LOCK.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };

    if ensure_data_dir().is_ok() {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(LOG_FILE) {
            let _ = writeln!(file, "{}", line);
        }
    }
}

pub fn info(message: &str, echo_stdout: bool) {
    log("INFO", message, echo_stdout);
}

pub fn warn(message: &str, echo_stdout: bool) {
    log("WARN", message, echo_stdout);
}

pub fn error(message: &str, echo_stdout: bool) {
    log("ERROR", message, echo_stdout);
}

/// Reads the last `max_lines` lines from `service.log`.
pub fn read_last_lines(max_lines: usize) -> Vec<String> {
    let cap = max_lines.clamp(1, 500);
    let content = match fs::read_to_string(LOG_FILE) {
        Ok(c) => c,
        Err(e) => return vec![format!("Gagal membaca {}: {}", LOG_FILE, e)],
    };

    let lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
    let start = lines.len().saturating_sub(cap);
    lines[start..].to_vec()
}
