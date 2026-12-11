//! Problem reports: a Markdown snapshot of what Otter was doing (built by the
//! GUI), the debug log and a screenshot, saved locally and sent to the
//! project's Sentry as attachments of an error event. Nothing leaves the
//! machine without consent (see `init`).

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where reports go. A DSN can only submit events, not read them, so it is
/// safe to ship in the binary. `SENTRY_DSN` at run time (or `OTTER_SENTRY_DSN`
/// at build time) points a build elsewhere; an empty value turns sending off.
const DEFAULT_DSN: &str =
    "https://80c431a36358482c835398434d30a5e3@o4512581684625408.ingest.de.sentry.io/4512581692424272";

/// The user agreed to automatic reports. Without it, only reports the user
/// sends by hand (tagged `report.kind=manual`) pass `before_send`.
static CONSENT: AtomicBool = AtomicBool::new(false);

pub fn set_consent(on: bool) {
    CONSENT.store(on, Ordering::Relaxed);
}

pub fn consent() -> bool {
    CONSENT.load(Ordering::Relaxed)
}

/// Starts the Sentry client. Call first thing in `main`, before threads or the
/// async runtime start, and keep the guard alive until exit (it flushes).
/// Panics are captured by the SDK; like every event they are only sent with
/// consent. Events carry no host name and no default PII, and their messages
/// are redacted like the attachments.
pub fn init(saved_consent: Option<bool>) -> sentry::ClientInitGuard {
    set_consent(saved_consent == Some(true));
    let dsn = std::env::var("SENTRY_DSN")
        .ok()
        .or_else(|| option_env!("OTTER_SENTRY_DSN").map(str::to_string))
        .unwrap_or_else(|| DEFAULT_DSN.to_string());
    let dsn = if dsn.trim().is_empty() { None } else { dsn.parse().ok() };
    let mut opts = sentry::ClientOptions::default();
    opts.dsn = dsn;
    opts.release = sentry::release_name!();
    opts.environment = Some(if cfg!(debug_assertions) { "development" } else { "production" }.into());
    opts.send_default_pii = false;
    opts.before_send = Some(Arc::new(|mut event| {
        let manual = event.tags.get("report.kind").map(String::as_str) == Some("manual");
        if !consent() && !manual {
            return None;
        }
        event.server_name = None;
        event.message = event.message.map(|m| redact(&m));
        for ex in event.exception.values.iter_mut() {
            ex.value = ex.value.as_deref().map(redact);
        }
        Some(event)
    }));
    sentry::init(opts)
}

pub struct Report {
    pub title: String,
    pub markdown: String,
    pub log: String,
    pub screenshot_png: Option<Vec<u8>>,
    /// Sent by the user from the report window (allowed without standing consent).
    pub manual: bool,
}

/// Sends the report as an error event with report.md, otter.log and
/// screenshot.png attached. Returns the event id, or None when it was not
/// sent (no consent, or sending is turned off).
pub fn send(r: Report) -> Option<String> {
    let id = sentry::with_scope(
        |scope| {
            scope.set_tag("report.kind", if r.manual { "manual" } else { "auto" });
            // Each hand-sent report is its own issue; errors still group by default.
            if r.manual {
                let id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos().to_string())
                    .unwrap_or_default();
                scope.set_fingerprint(Some(&["manual-report", id.as_str()]));
            }
            scope.add_attachment(sentry::protocol::Attachment {
                buffer: r.markdown.into_bytes(),
                filename: "report.md".into(),
                content_type: Some("text/markdown".into()),
                ..Default::default()
            });
            scope.add_attachment(sentry::protocol::Attachment {
                buffer: r.log.into_bytes(),
                filename: "otter.log".into(),
                content_type: Some("text/plain".into()),
                ..Default::default()
            });
            if let Some(png) = r.screenshot_png {
                scope.add_attachment(sentry::protocol::Attachment {
                    buffer: png,
                    filename: "screenshot.png".into(),
                    content_type: Some("image/png".into()),
                    ..Default::default()
                });
            }
        },
        || sentry::capture_message(&redact(&r.title), sentry::Level::Error),
    );
    if id.is_nil() {
        crate::diag::warn("error report not sent (no consent or sending turned off)");
        None
    } else {
        crate::diag::info(format!("error report sent to Sentry, event {id}"));
        Some(id.simple().to_string())
    }
}

/// Removes the home directory and the user name from text that goes into a
/// report (mount points such as /run/media/<user>/… carry it too).
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    if let Some(home) = dirs::home_dir() {
        let home = home.to_string_lossy().into_owned();
        if home.len() > 1 {
            out = out.replace(&home, "~");
        }
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    if user.len() >= 2 {
        for (a, b) in [("/", "/"), ("\\", "\\")] {
            out = out.replace(&format!("{a}{user}{b}"), &format!("{a}<user>{b}"));
        }
    }
    out
}

pub fn system_info() -> String {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut s = format!(
        "- Otter: v{}\n- OS: {} ({})\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    #[cfg(target_os = "linux")]
    {
        let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        if let Some(name) = os
            .lines()
            .find_map(|l| l.strip_prefix("PRETTY_NAME="))
            .map(|v| v.trim_matches('"'))
        {
            s.push_str(&format!("- Distribution: {name}\n"));
        }
        if let Ok(k) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            s.push_str(&format!("- Kernel: {}\n", k.trim()));
        }
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if !session.is_empty() || !desktop.is_empty() {
            s.push_str(&format!("- Session: {session} {desktop}\n"));
        }
    }
    s
}

/// Recent kernel messages about USB and storage (Linux), where a pen that
/// hangs or resets shows up even when the app only sees "I/O error".
pub fn kernel_log() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let out = std::process::Command::new("journalctl")
            .args(["-k", "--since", "-60min", "--no-pager", "-o", "short-iso"])
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let re = regex::Regex::new(
            r"(?i)\busb \d|usb-storage|\bsd[a-z]+\b|\bsr\d\b|scsi|I/O error|FAT-fs|SONiX|blk_update|reset",
        )
        .ok()?;
        let lines: Vec<&str> = text.lines().filter(|l| re.is_match(l)).collect();
        if lines.is_empty() {
            return None;
        }
        let start = lines.len().saturating_sub(60);
        Some(lines[start..].join("\n"))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Saves `report.md`, `otter.log` (and `screenshot.png`) in a new folder under the cache
/// directory and returns that folder.
pub fn save(markdown: &str, screenshot_png: Option<&[u8]>) -> Result<PathBuf> {
    let dir = dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("otter")
        .join("reports")
        .join(chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string());
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(dir.join("report.md"), markdown)?;
    if let Some(png) = screenshot_png {
        std::fs::write(dir.join("screenshot.png"), png)?;
    }
    // The fuller debug log (still small: at most 200 KB), redacted like the report.
    std::fs::write(dir.join("otter.log"), redact(&crate::diag::tail(200 << 10)))?;
    Ok(dir)
}

/// Encodes an RGBA screenshot as PNG.
#[cfg(feature = "gui")]
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// The debug log as it is attached to a report: the last 200 KB, redacted.
pub fn log_attachment() -> String {
    redact(&crate::diag::tail(200 << 10))
}

/// Opens an https URL or a local folder with the desktop's default handler.
pub fn open(target: &str) {
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(target).spawn();
    #[cfg(windows)]
    {
        if target.starts_with("https://") {
            let _ = std::process::Command::new("rundll32.exe")
                .args(["url.dll,FileProtocolHandler", target])
                .spawn();
        } else {
            let _ = std::process::Command::new("explorer.exe").arg(target).spawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_removes_home_and_user() {
        let Some(home) = dirs::home_dir() else { return };
        let user = std::env::var("USER").unwrap_or_default();
        if user.len() < 2 {
            return;
        }
        let text = format!("{}/x and /run/media/{user}/PEN", home.display());
        let out = redact(&text);
        assert_eq!(out, "~/x and /run/media/<user>/PEN");
    }
}
