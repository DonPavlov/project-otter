//! Application config and self-updater (GitHub Releases API or JSON manifest).

use crate::api::Client;
use crate::progress::{Phase, ProgressSink, url_host};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const DEFAULT_UPDATE_URL: &str =
    "https://api.github.com/repos/DonPavlov/project-otter/releases/latest";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// GitHub Releases latest URL or custom update manifest JSON URL.
    pub update_url: String,
    pub auto_check_app_update: bool,
    pub auto_sync_on_connect: bool,
    pub connections: usize,
    pub parallel: usize,
    pub keep_cache: bool,
    pub include_software_updates: bool,
    pub include_kondoo: bool,
    /// Send error reports automatically: None = not asked yet.
    pub error_reports: Option<bool>,
    /// Backup folder for the pen's recordings (None = Documents/Otter Recordings).
    pub recordings_dir: Option<PathBuf>,
    /// Copy new recordings into the backup folder without asking (else Otter asks when
    /// there are new ones). A new name, so 0.2.6/0.2.7's automatic default is not kept.
    pub always_backup_recordings: bool,
    /// A recordings backup exists in `recordings_dir`; if its index vanishes, the folder is missing.
    pub recordings_backup_made: bool,
    /// Store shown in the GUI: "bookii" (Tessloff, Kondoo) or "tiptoi".
    pub store: String,
    /// Serial of the tiptoi pen used last.
    pub tiptoi_pen: Option<String>,
    /// Backup folder for tiptoi pens (None = Documents/Otter tiptoi Backups).
    pub tiptoi_backup_dir: Option<PathBuf>,
    /// GUI language: "de" or "en".
    pub language: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            update_url: std::env::var("OTTER_UPDATE_URL")
                .unwrap_or_else(|_| DEFAULT_UPDATE_URL.into()),
            auto_check_app_update: true,
            auto_sync_on_connect: false,
            connections: 4,
            parallel: 2,
            keep_cache: true,
            include_software_updates: true,
            include_kondoo: true,
            error_reports: None,
            recordings_dir: None,
            always_backup_recordings: false,
            recordings_backup_made: false,
            store: "bookii".into(),
            tiptoi_pen: None,
            tiptoi_backup_dir: None,
            language: "de".into(),
        }
    }
}

impl AppConfig {
    pub fn recordings_dir(&self) -> PathBuf {
        self.recordings_dir
            .clone()
            .unwrap_or_else(crate::recordings::default_dir)
    }

    pub fn path() -> PathBuf {
        crate::paths::config_dir().join("config.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&p, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub current: Version,
    pub latest: Version,
    pub download_url: String,
    pub api_asset_url: Option<String>,
    pub sha256_url: Option<String>,
    pub sha256: Option<String>,
    pub notes: String,
    pub is_newer: bool,
}

#[derive(Debug, Deserialize)]
struct SimpleManifest {
    version: String,
    url: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    notes: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Default, Deserialize)]
struct GithubAsset {
    name: String,
    #[serde(default)]
    url: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn parse_version(raw: &str) -> Result<Version> {
    let trimmed = raw.trim().trim_start_matches('v').trim_start_matches('V');
    Version::parse(trimmed).with_context(|| format!("invalid version {raw:?}"))
}

/// The AppImage this process runs from, if any: updates replace that file, not the binary inside.
pub fn appimage_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())
}

fn select_platform_asset(assets: &[GithubAsset]) -> Option<&GithubAsset> {
    select_asset(assets, std::env::consts::OS, std::env::consts::ARCH, appimage_path().is_some())
}

/// The release binary for `os`/`arch` (the AppImage when running as one); an Apple silicon Mac
/// may run the Intel one (Rosetta).
fn select_asset<'a>(assets: &'a [GithubAsset], os: &str, arch: &str, appimage: bool) -> Option<&'a GithubAsset> {
    if appimage {
        let want = format!("otter-{os}-{arch}.appimage");
        return assets.iter().find(|a| a.name.to_lowercase() == want);
    }
    let find = |arch: &str| {
        let names = [format!("otter-{os}-{arch}"), format!("otter-{arch}-unknown-{os}")];
        assets.iter().find(|a| {
            let n = a.name.to_lowercase();
            let stem = n.strip_suffix(".exe").unwrap_or(&n);
            names.iter().any(|x| x == stem)
        })
    };
    find(arch).or_else(|| (os == "macos" && arch == "aarch64").then(|| find("x86_64")).flatten())
}

fn is_github_https_host(raw_url: &str, api_only: bool) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw_url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if api_only {
        host.eq_ignore_ascii_case("api.github.com")
    } else {
        host.eq_ignore_ascii_case("github.com")
            || host.eq_ignore_ascii_case("api.github.com")
            || host.to_ascii_lowercase().ends_with(".github.com")
            || host
                .to_ascii_lowercase()
                .ends_with(".githubusercontent.com")
    }
}

/// Parses either a simple JSON manifest or a GitHub Releases API response.
pub fn parse_release_payload(body: &str, current_str: &str) -> Result<UpdateInfo> {
    let current = parse_version(current_str)?;
    if let Ok(m) = serde_json::from_str::<SimpleManifest>(body) {
        let latest = parse_version(&m.version)?;
        return Ok(UpdateInfo {
            is_newer: latest > current,
            current,
            latest,
            download_url: m.url,
            api_asset_url: None,
            sha256_url: None,
            sha256: m.sha256.map(|s| s.trim().to_lowercase()),
            notes: m.notes,
        });
    }
    if let Ok(gh) = serde_json::from_str::<GithubRelease>(body) {
        let latest = parse_version(&gh.tag_name)?;
        let asset = select_platform_asset(&gh.assets)
            .context("release has no matching binary asset for this OS/architecture")?;
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|s| s.trim().to_lowercase());
        let sha_name = format!("{}.sha256", asset.name).to_lowercase();
        let sha256_url = gh
            .assets
            .iter()
            .find(|a| a.name.to_lowercase() == sha_name)
            .map(|a| {
                if !a.url.is_empty() {
                    a.url.clone()
                } else {
                    a.browser_download_url.clone()
                }
            });
        let api_asset_url = (!asset.url.is_empty()).then(|| asset.url.clone());
        return Ok(UpdateInfo {
            is_newer: latest > current,
            current,
            latest,
            download_url: asset.browser_download_url.clone(),
            api_asset_url,
            sha256_url,
            sha256,
            notes: gh.body,
        });
    }
    bail!("unrecognized update manifest format (expected JSON manifest or GitHub release JSON)")
}

fn github_auth_token() -> Option<String> {
    if let Ok(t) = std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN")) {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub async fn check(api: &Client, url: &str) -> Result<UpdateInfo> {
    let url = url.trim();
    if url.is_empty() {
        bail!("no update URL configured (set it in Settings or pass --url)");
    }
    let parsed = reqwest::Url::parse(url).context("invalid update URL")?;
    if parsed.scheme() != "https" {
        bail!("refusing non-HTTPS update URL: {url}");
    }
    let mut req = api
        .http
        .get(url)
        .header(
            reqwest::header::ACCEPT,
            "application/vnd.github+json, application/json",
        )
        .timeout(std::time::Duration::from_secs(30));
    if is_github_https_host(url, true)
        && let Some(tok) = github_auth_token()
    {
        req = req.bearer_auth(tok);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("fetching {url}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        bail!(
            "no published release found yet (for private GitHub repos, log in with `gh auth login` or set GITHUB_TOKEN)"
        );
    }
    if !resp.status().is_success() {
        bail!("{url}: HTTP {}", resp.status());
    }
    let text = resp.text().await?;
    parse_release_payload(&text, APP_VERSION)
}

#[allow(dead_code)]
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher)?;
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads the updated binary over HTTPS, requires SHA-256 verification, and atomically replaces current_exe.
pub async fn apply(api: &Client, info: &UpdateInfo, sink: &dyn ProgressSink) -> Result<PathBuf> {
    let exe = match appimage_path() {
        Some(p) => p,
        None => std::env::current_exe().context("locating current executable")?,
    };
    #[cfg(target_os = "macos")]
    if exe.to_string_lossy().contains(".app/Contents/MacOS") {
        bail!(
            "cannot self-replace inside a signed macOS .app bundle; download the new release manually"
        );
    }
    let parent = exe
        .parent()
        .context("current executable has no parent dir")?;
    let tmp = parent.join(format!(".otter-update-{}.tmp", std::process::id()));
    let id = sink.start(
        format!("app update v{}", info.latest),
        0,
        Phase::Connecting,
        url_host(&info.download_url),
    );

    let res: Result<PathBuf> = async {
        let tok = github_auth_token();
        // Resolve expected SHA-256 (manifest/digest or companion .sha256 release asset).
        let expected_sha = if let Some(s) = &info.sha256 {
            Some(s.clone())
        } else if let Some(sha_u) = &info.sha256_url {
            let p = reqwest::Url::parse(sha_u).context("invalid sha256 URL")?;
            if p.scheme() != "https" {
                bail!("refusing non-HTTPS sha256 URL");
            }
            let mut r = api.http.get(sha_u);
            if is_github_https_host(sha_u, true) {
                r = r.header(reqwest::header::ACCEPT, "application/octet-stream");
                if let Some(t) = &tok {
                    r = r.bearer_auth(t);
                }
            }
            let body = r.send().await?.error_for_status()?.text().await?;
            body.split_whitespace()
                .next()
                .map(|s| s.trim().to_lowercase())
        } else {
            None
        };
        let expected_sha = expected_sha
            .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .context("refusing to install update without a valid SHA-256 checksum")?;

        let (dl_url, use_api_asset) = match (&info.api_asset_url, &tok) {
            (Some(api_u), Some(_)) if is_github_https_host(api_u, true) => (api_u.as_str(), true),
            _ => (info.download_url.as_str(), false),
        };
        let parsed_dl = reqwest::Url::parse(dl_url).context("invalid download URL")?;
        if parsed_dl.scheme() != "https" {
            bail!("refusing non-HTTPS download URL: {dl_url}");
        }
        let mut req = api.http.get(dl_url);
        if use_api_asset {
            req = req.header(reqwest::header::ACCEPT, "application/octet-stream");
            if let Some(t) = &tok {
                req = req.bearer_auth(t);
            }
        } else if is_github_https_host(dl_url, false)
            && let Some(t) = &tok
        {
            req = req.bearer_auth(t);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("downloading {dl_url}"))?;
        if !resp.status().is_success() {
            bail!("{dl_url}: HTTP {}", resp.status());
        }
        if let Some(len) = resp.content_length() {
            sink.set_len(id, len);
        }
        sink.set_phase(id, Phase::Downloading { segments: 1 });
        let mut out = tokio::fs::File::create(&tmp).await?;
        let mut hasher = Sha256::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            if sink.is_cancelled() {
                drop(out);
                let _ = tokio::fs::remove_file(&tmp).await;
                bail!("cancelled");
            }
            let chunk = chunk?;
            hasher.update(&chunk);
            out.write_all(&chunk).await?;
            sink.inc(id, chunk.len() as u64);
        }
        out.sync_all().await?;
        drop(out);

        sink.set_phase(id, Phase::Verifying);
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if actual != expected_sha {
            let _ = tokio::fs::remove_file(&tmp).await;
            bail!("SHA-256 mismatch: expected {expected_sha}, got {actual}");
        }

        #[cfg(unix)]
        {
            let mut perms = std::fs::metadata(&tmp)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&tmp, perms)?;
            std::fs::rename(&tmp, &exe).with_context(|| format!("replacing {}", exe.display()))?;
        }
        #[cfg(windows)]
        {
            let old = exe.with_extension("exe.old");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&exe, &old).with_context(|| format!("backing up {}", exe.display()))?;
            if let Err(e) = std::fs::rename(&tmp, &exe) {
                let _ = std::fs::rename(&old, &exe);
                return Err(e).with_context(|| format!("replacing {}", exe.display()));
            }
        }
        Ok(exe)
    }
    .await;

    match &res {
        Ok(p) => sink.finish(id, true, format!("updated {}", p.display())),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            sink.finish(id, false, format!("{e:#}"));
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_manifest() {
        let json = r#"{"version":"0.3.0","url":"https://example.invalid/otter","sha256":"AABB","notes":"faster"}"#;
        let info = parse_release_payload(json, "0.2.0").unwrap();
        assert!(info.is_newer);
        assert_eq!(info.latest, Version::new(0, 3, 0));
        assert_eq!(info.sha256.as_deref(), Some("aabb"));
    }

    #[test]
    fn parses_github_release() {
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let json = format!(
            r#"{{"tag_name":"v0.2.0","body":"same","assets":[{{"name":"otter-{os}-{arch}","browser_download_url":"https://example.invalid/bin","digest":"sha256:1234"}}]}}"#
        );
        let info = parse_release_payload(&json, "0.2.0").unwrap();
        assert!(!info.is_newer);
        assert_eq!(info.sha256.as_deref(), Some("1234"));
    }

    fn assets(names: &[&str]) -> Vec<GithubAsset> {
        names
            .iter()
            .map(|n| GithubAsset {
                name: n.to_string(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn picks_the_binary_for_each_platform() {
        let all = assets(&[
            "otter-linux-x86_64",
            "otter-linux-x86_64.sha256",
            "otter-linux-x86_64.AppImage",
            "otter-linux-x86_64.AppImage.sha256",
            "otter-macos-x86_64",
            "otter-macos-x86_64.sha256",
            "otter-windows-x86_64.exe",
            "otter-windows-x86_64.exe.sha256",
        ]);
        let pick = |os, arch| select_asset(&all, os, arch, false).map(|a| a.name.as_str());
        assert_eq!(pick("linux", "x86_64"), Some("otter-linux-x86_64"));
        assert_eq!(pick("windows", "x86_64"), Some("otter-windows-x86_64.exe"));
        assert_eq!(pick("macos", "x86_64"), Some("otter-macos-x86_64"));
        // Rosetta runs the Intel build; other systems cannot run a foreign architecture.
        assert_eq!(pick("macos", "aarch64"), Some("otter-macos-x86_64"));
        assert_eq!(pick("linux", "aarch64"), None);
        assert_eq!(pick("windows", "aarch64"), None);
        // Running as an AppImage, the update is the AppImage; never the plain binary.
        let app = |os, arch| select_asset(&all, os, arch, true).map(|a| a.name.as_str());
        assert_eq!(app("linux", "x86_64"), Some("otter-linux-x86_64.AppImage"));
        assert_eq!(app("linux", "aarch64"), None);
    }

    #[test]
    fn prefers_a_native_apple_silicon_binary() {
        let all = assets(&["otter-macos-x86_64", "otter-macos-aarch64"]);
        let got = select_asset(&all, "macos", "aarch64", false).map(|a| a.name.as_str());
        assert_eq!(got, Some("otter-macos-aarch64"));
    }

    #[test]
    fn rejects_non_github_host_for_token() {
        assert!(is_github_https_host(
            "https://api.github.com/repos/a/b/releases/latest",
            true
        ));
        assert!(is_github_https_host(
            "https://github.com/a/b/releases/download/v1/bin",
            false
        ));
        assert!(!is_github_https_host(
            "http://api.github.com/repos/a/b",
            true
        ));
        assert!(!is_github_https_host(
            "https://evil.example/https://api.github.com/x",
            true
        ));
        assert!(!is_github_https_host(
            "https://api.github.com.evil.example/x",
            true
        ));
    }
}
