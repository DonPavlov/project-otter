//! Problem reports: a Markdown snapshot of what Otter was doing (built by the
//! GUI), saved locally with a screenshot, and filed as a GitHub issue either
//! directly (when a GitHub token is available) or through a pre-filled
//! "new issue" page in the browser. No token is ever built into the binary.

use crate::api::Client;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// "owner/name" of the project's GitHub repository, from Cargo.toml.
fn repo_slug() -> &'static str {
    env!("CARGO_PKG_REPOSITORY")
        .trim_end_matches('/')
        .trim_start_matches("https://github.com/")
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
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// GitHub token from GITHUB_TOKEN / GH_TOKEN or a logged-in `gh`, looked up once.
pub fn token() -> Option<&'static str> {
    static TOKEN: OnceLock<Option<String>> = OnceLock::new();
    TOKEN.get_or_init(crate::updater::github_auth_token).as_deref()
}

/// Files the issue through the GitHub API and returns its web URL.
pub async fn create_issue(api: &Client, title: &str, body: &str) -> Result<String> {
    let Some(tok) = token() else {
        bail!("no GitHub token (log in with `gh auth login` or set GITHUB_TOKEN)");
    };
    let url = format!("https://api.github.com/repos/{}/issues", repo_slug());
    let resp = api
        .http
        .post(&url)
        .bearer_auth(tok)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .json(&serde_json::json!({ "title": title, "body": body }))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .context("contacting GitHub")?;
    let status = resp.status();
    let json: serde_json::Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "GitHub refused the issue ({status}): {}",
            json["message"].as_str().unwrap_or("no details")
        );
    }
    Ok(json["html_url"].as_str().unwrap_or_default().to_string())
}

/// A pre-filled "new issue" page. Browsers and GitHub cap URL length, so a
/// long body is cut, with a note to attach the saved report.md.
pub fn new_issue_url(title: &str, body: &str, saved: Option<&Path>) -> String {
    const MAX_BODY: usize = 5500;
    let body = if body.len() > MAX_BODY {
        let mut cut = MAX_BODY;
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        let where_ = saved
            .map(|p| redact(&p.join("report.md").display().to_string()))
            .unwrap_or_else(|| "the saved report.md".into());
        format!(
            "{}\n\n…(cut to fit the link; please attach {where_})",
            &body[..cut]
        )
    } else {
        body.to_string()
    };
    let mut url = reqwest::Url::parse(&format!("https://github.com/{}/issues/new", repo_slug()))
        .expect("static URL");
    url.query_pairs_mut()
        .append_pair("title", title)
        .append_pair("body", &body);
    url.into()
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
    fn repo_slug_is_owner_and_name() {
        assert_eq!(repo_slug().split('/').count(), 2);
    }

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

    #[test]
    fn issue_url_is_capped_and_encoded() {
        let body = "x & y ".repeat(5000);
        let url = new_issue_url("t", &body, None);
        assert!(url.starts_with("https://github.com/"));
        assert!(url.len() < 20_000);
        assert!(!url.contains(" & "));
    }
}
