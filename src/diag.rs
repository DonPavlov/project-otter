//! Internal debug log: what happened and in which order (pen connects and
//! mounts, tasks and their phases, progress steps, retries, errors), written to
//! `<cache>/otter/logs/otter.log`. At 1 MiB the file rotates to `otter.log.1`,
//! so it never takes more than about 2 MiB. Problem reports include its tail.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_BYTES: u64 = 1 << 20;

static LOG: Mutex<Option<File>> = Mutex::new(None);

pub fn path() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("otter")
        .join("logs")
        .join("otter.log")
}

fn open() -> Option<File> {
    let p = path();
    std::fs::create_dir_all(p.parent()?).ok()?;
    OpenOptions::new().create(true).append(true).open(p).ok()
}

/// Appends one timestamped line. Never fails the caller; logging is best effort.
pub fn log(level: &str, msg: impl AsRef<str>) {
    let line = format!(
        "{} {level:<5} {}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
        msg.as_ref().replace('\n', " | ")
    );
    let Ok(mut guard) = LOG.lock() else {
        return;
    };
    if guard.is_none() {
        *guard = open();
    }
    let Some(f) = guard.as_mut() else {
        return;
    };
    if f.metadata().map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
        let p = path();
        let _ = std::fs::rename(&p, p.with_extension("log.1"));
        *guard = open();
    }
    if let Some(f) = guard.as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn info(msg: impl AsRef<str>) {
    log("INFO", msg);
}
pub fn warn(msg: impl AsRef<str>) {
    log("WARN", msg);
}
pub fn error(msg: impl AsRef<str>) {
    log("ERROR", msg);
}

/// Records start-up facts and routes panics into the log too.
pub fn init(mode: &str) {
    info(format!(
        "otter v{} starting ({mode}) on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        error(format!("panic: {p}"));
        prev(p);
    }));
}

/// The last `max_bytes` of the log (across the rotated file too), starting
/// at a line boundary.
pub fn tail(max_bytes: usize) -> String {
    let p = path();
    let mut text = String::new();
    for f in [p.with_extension("log.1"), p] {
        let Ok(mut file) = File::open(&f) else {
            continue;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let start = len.saturating_sub(max_bytes as u64);
        if file.seek(SeekFrom::Start(start)).is_ok() {
            let mut buf = Vec::new();
            let _ = file.read_to_end(&mut buf);
            text.push_str(&String::from_utf8_lossy(&buf));
        }
    }
    if text.len() > max_bytes {
        let mut cut = text.len() - max_bytes;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
    match text.find('\n') {
        Some(i) if text.len() >= max_bytes / 2 => text[i + 1..].to_string(),
        _ => text,
    }
}
