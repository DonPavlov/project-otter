//! Tessloff media server client (endpoints observed from the vendor's desktop app, for interoperability).

use crate::progress::{Phase, ProgressSink, TaskId};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[allow(unused_mut)]
fn write_all_at_offset(
    file: &std::fs::File,
    mut data: &[u8],
    mut offset: u64,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        file.write_all_at(data, offset)
    }
    #[cfg(windows)]
    {
        while !data.is_empty() {
            let n = file.seek_write(data, offset)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "short seek_write",
                ));
            }
            data = &data[n..];
            offset += n as u64;
        }
        Ok(())
    }
}

pub const MEDIA_BASE: &str = "https://www.bookii-medienservice.de/Medienserver-1.0/api";
pub const FILES_BASE: &str = "https://www.bookii-streamingservice.de/files";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Publisher {
    pub publisher_id: i64,
    #[serde(default)]
    pub name: String,
}

/// BookMedia as returned by /download/medias (field names as the server spells them).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Media {
    #[serde(rename = "mediaId", default)]
    pub media_id: i64,
    pub mid: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(rename = "thumbMD5", default)]
    pub thumb_md5: Option<String>,
    #[serde(rename = "fileMD5", default)]
    pub file_md5: Option<String>,
    #[serde(rename = "bookAreaCode", default)]
    pub area: String,
    #[serde(default)]
    pub isbn: Option<String>,
    #[serde(default)]
    pub volume: Option<i64>,
    #[serde(rename = "coverUrl", default)]
    pub cover_url: Option<serde_json::Value>,
    #[serde(rename = "mediaType", default)]
    pub media_type: Option<String>,
    #[serde(rename = "mediaStatus", default)]
    pub media_status: Option<String>,
    #[serde(rename = "versionCount", default)]
    pub version_count: i64,
    pub publisher: Publisher,
    #[serde(default)]
    pub describtion: Option<String>,
}

impl Media {
    pub fn mid5(&self) -> String {
        format!("{:05}", self.mid)
    }
    pub fn png_url(&self) -> String {
        format!(
            "{FILES_BASE}/{}/{}/{}_{}.png",
            self.publisher.publisher_id, self.mid, self.mid, self.area
        )
    }
    pub fn kii_url(&self, version: i64) -> String {
        format!(
            "{FILES_BASE}/{}/{}/{}/{}_{}.kii",
            self.publisher.publisher_id,
            self.mid,
            version,
            self.mid5(),
            self.area
        )
    }
    /// Book description read by the pen, byte-compatible with DownloadUtil.SaveTxt.
    pub fn txt(&self) -> String {
        let cover = match &self.cover_url {
            Some(serde_json::Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        let o = |s: &Option<String>| s.clone().unwrap_or_default();
        [
            format!("Name: {}", self.title),
            format!("Publisher: {}", self.publisher.name),
            format!("Author: {}", o(&self.author)),
            format!("Book Version: {}", self.version_count),
            format!("URL: {cover}"),
            format!("ThumbMD5: {}", o(&self.thumb_md5)),
            format!("FileMD5: {}", o(&self.file_md5)),
            format!("Book Area Code: {}", self.area),
            format!("Type: {}", o(&self.media_type)),
            format!("ISBN: {}", o(&self.isbn)),
            format!("Volume: {}", self.volume.unwrap_or(0)),
        ]
        .iter()
        .map(|l| format!("{l}\r\n"))
        .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SegState {
    total: u64,
    #[serde(default)]
    validator: Option<String>,
    /// (start, done_offset, end) per segment
    segs: Vec<(u64, u64, u64)>,
}

/// Wait before retry `attempt`; tests keep it short.
fn backoff(attempt: u64) -> Duration {
    if cfg!(test) {
        Duration::from_millis(10 * attempt)
    } else {
        Duration::from_secs(2 * attempt)
    }
}

#[derive(Clone)]
pub struct Client {
    pub http: reqwest::Client,
    /// Parallel Range connections per file.
    pub segments: usize,
}

const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";

impl Client {
    pub fn new(segments: usize) -> Result<Client> {
        let http = reqwest::Client::builder()
            // A common browser User-Agent: requests look like ordinary downloads
            // and do not name or link this project.
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(45))
            .pool_max_idle_per_host(16)
            .build()?;
        Ok(Client {
            http,
            segments: segments.clamp(1, 16),
        })
    }

    async fn get_text(&self, url: &str) -> Result<String> {
        let mut last = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(backoff(attempt)).await;
            }
            match self
                .http
                .get(url)
                .timeout(Duration::from_secs(120))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => return Ok(r.text().await?),
                Ok(r) => last = Some(anyhow::anyhow!("{url}: HTTP {}", r.status())),
                Err(e) => last = Some(anyhow::anyhow!("{url}: {e}")),
            }
        }
        Err(last.unwrap())
    }

    pub async fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let r = self
            .http
            .get(url)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        if !r.status().is_success() {
            bail!("{url}: HTTP {}", r.status());
        }
        Ok(r.bytes().await?.to_vec())
    }

    /// Latest downloadable version per MID.
    pub async fn versions(&self) -> Result<BTreeMap<String, i64>> {
        let t = self
            .get_text(&format!("{MEDIA_BASE}/download/versions"))
            .await?;
        serde_json::from_str(&t).context("parsing versions")
    }

    /// Metadata for MIDs; the server expects a JSON array without brackets.
    pub async fn medias(&self, mids: &[String]) -> Result<Vec<Media>> {
        let mut out = Vec::new();
        for chunk in mids.chunks(150) {
            let list = chunk
                .iter()
                .map(|m| format!("\"{m}\""))
                .collect::<Vec<_>>()
                .join(",");
            let t = self
                .get_text(&format!("{MEDIA_BASE}/download/medias?mids={list}"))
                .await?;
            let mut v: Vec<Media> = serde_json::from_str(&t).context("parsing medias")?;
            out.append(&mut v);
        }
        Ok(out)
    }

    pub async fn software_version(&self, kind: &str) -> Result<i64> {
        let t = self
            .get_text(&format!("{MEDIA_BASE}/software/{kind}/version"))
            .await?;
        t.trim()
            .parse()
            .with_context(|| format!("bad {kind} version {t:?}"))
    }

    /// Opt-in telemetry upload matching the original app.
    /// Content-Length and ETag/Last-Modified validator from HEAD.
    pub async fn remote_meta(&self, url: &str) -> Result<Option<(u64, Option<String>)>> {
        let r = self
            .http
            .head(url)
            .timeout(Duration::from_secs(60))
            .send()
            .await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !r.status().is_success() {
            bail!("{url}: HTTP {}", r.status());
        }
        let Some(len) = r
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
        else {
            return Ok(None);
        };
        let validator = r
            .headers()
            .get(reqwest::header::ETAG)
            .or_else(|| r.headers().get(reqwest::header::LAST_MODIFIED))
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Ok(Some((len, validator)))
    }

    /// Content-Length from HEAD; /download/fileSize is off by ~512 bytes.
    pub async fn remote_len(&self, url: &str) -> Result<Option<u64>> {
        Ok(self.remote_meta(url).await?.map(|(len, _)| len))
    }

    /// Downloads `url` to `dest` via parallel resumable Range segments, reusing verified local cache if intact.
    pub async fn download(
        &self,
        url: &str,
        dest: &Path,
        task_id: TaskId,
        mid: Option<&str>,
        expected_md5: Option<&str>,
        sink: &dyn ProgressSink,
    ) -> Result<u64> {
        if sink.is_job_cancelled(mid) {
            bail!("cancelled");
        }
        sink.set_phase(task_id, Phase::Connecting);
        let (len, validator) = self
            .remote_meta(url)
            .await?
            .with_context(|| format!("{url}: not found"))?;
        sink.set_len(task_id, len);

        if dest.is_file() {
            sink.set_phase(task_id, Phase::Verifying);
            let p = dest.to_path_buf();
            let md5_s = expected_md5.map(str::to_string);
            let cached_ok = tokio::task::spawn_blocking(move || {
                crate::checksum::verify_cached(&p, len, md5_s.as_deref())
            })
            .await??;
            if cached_ok.is_some() {
                sink.set_pos(task_id, len);
                sink.log(format!(
                    "Cache hit (checksum OK): {}",
                    dest.file_name().unwrap_or_default().to_string_lossy()
                ));
                return Ok(len);
            }
        }

        let n = if self.segments <= 1 || len < 4 << 20 {
            1
        } else {
            self.segments as u64
        };
        let mut part_os = dest.as_os_str().to_os_string();
        part_os.push(".part");
        let part_path = std::path::PathBuf::from(part_os);
        let mut state_os = dest.as_os_str().to_os_string();
        state_os.push(".segstate");
        let state_path = std::path::PathBuf::from(state_os);

        let state = std::fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<SegState>(&b).ok())
            .filter(|s| {
                s.total == len
                    && (validator.is_none() || s.validator == validator)
                    && part_path
                        .metadata()
                        .map(|m| m.len() == len)
                        .unwrap_or(false)
            })
            .unwrap_or_else(|| {
                let seg_len = len.div_ceil(n);
                let segs = (0..n)
                    .map(|i| {
                        let start = i * seg_len;
                        let end = (start + seg_len).min(len);
                        (start, start, end)
                    })
                    .filter(|(s, _, e)| s < e)
                    .collect();
                SegState {
                    total: len,
                    validator: validator.clone(),
                    segs,
                }
            });

        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(&part_path)
            .with_context(|| format!("opening {}", part_path.display()))?;
        if file.metadata()?.len() != len {
            file.set_len(len)?;
        }
        let file = Arc::new(file);

        let seg_count = state.segs.len();
        let have: u64 = state
            .segs
            .iter()
            .map(|(s, cur, _)| cur.saturating_sub(*s))
            .sum();
        sink.set_pos(task_id, have);
        sink.set_phase(
            task_id,
            Phase::Downloading {
                segments: seg_count,
            },
        );

        let shared_state = Arc::new(Mutex::new(state));
        let _ = std::fs::write(
            &state_path,
            serde_json::to_vec(&*shared_state.lock().unwrap())?,
        );

        let results = futures_util::future::join_all((0..seg_count).map(|idx| {
            self.fetch_segment(
                url,
                file.clone(),
                shared_state.clone(),
                state_path.clone(),
                idx,
                seg_count,
                task_id,
                mid,
                sink,
            )
        }))
        .await;
        for r in results {
            if let Err(e) = r {
                if sink.is_job_cancelled(mid) {
                    drop(file);
                    let _ = std::fs::remove_file(&part_path);
                    let _ = std::fs::remove_file(&state_path);
                }
                return Err(e);
            }
        }
        if sink.is_job_cancelled(mid) {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            let _ = std::fs::remove_file(&state_path);
            bail!("cancelled");
        }

        file.sync_data()?;
        drop(file);
        if std::fs::metadata(&part_path)?.len() != len {
            bail!("{url}: incomplete file length");
        }
        sink.set_phase(task_id, Phase::Verifying);
        let p_check = part_path.clone();
        let md5_s = expected_md5.map(str::to_string);
        let verified = tokio::task::spawn_blocking(move || {
            crate::checksum::verify_and_record(&p_check, len, md5_s.as_deref())
        })
        .await?;
        let sha = match verified {
            Ok(sha) => sha,
            Err(e) => {
                // Purge corrupted partial download so retries start fresh instead of failing forever.
                let _ = std::fs::remove_file(&part_path);
                let _ = std::fs::remove_file(&state_path);
                let _ = std::fs::remove_file(crate::checksum::sidecar_path(&part_path));
                return Err(e);
            }
        };
        let _ = std::fs::remove_file(crate::checksum::sidecar_path(&part_path));
        std::fs::rename(&part_path, dest)?;
        let _ = crate::checksum::write_sidecar(dest, &sha, len);
        let _ = std::fs::remove_file(&state_path);
        Ok(len)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_segment(
        &self,
        url: &str,
        file: Arc<std::fs::File>,
        state: Arc<Mutex<SegState>>,
        state_path: std::path::PathBuf,
        idx: usize,
        seg_count: usize,
        task_id: TaskId,
        mid: Option<&str>,
        sink: &dyn ProgressSink,
    ) -> Result<()> {
        const MAX_ATTEMPTS: u64 = 8;
        let mut last_err = None;
        for attempt in 0..MAX_ATTEMPTS {
            if sink.is_job_cancelled(mid) {
                bail!("cancelled");
            }
            if attempt > 0 {
                let reason = last_err
                    .as_ref()
                    .map(|e: &anyhow::Error| e.to_string())
                    .unwrap_or_default();
                sink.set_phase(
                    task_id,
                    Phase::Retrying {
                        attempt,
                        max: MAX_ATTEMPTS,
                        reason,
                    },
                );
                tokio::time::sleep(backoff(attempt)).await;
                if sink.is_job_cancelled(mid) {
                    bail!("cancelled");
                }
                sink.set_phase(
                    task_id,
                    Phase::Downloading {
                        segments: seg_count,
                    },
                );
            }

            let (mut cursor, end) = {
                let st = state.lock().unwrap();
                let (_, cur, end) = st.segs[idx];
                (cur, end)
            };
            if cursor >= end {
                return Ok(());
            }

            let res: Result<()> = async {
                let r = self
                    .http
                    .get(url)
                    .header(
                        reqwest::header::RANGE,
                        format!("bytes={}-{}", cursor, end - 1),
                    )
                    .send()
                    .await?;
                let status = r.status();
                if status != reqwest::StatusCode::PARTIAL_CONTENT
                    && !(seg_count == 1 && cursor == 0 && status.is_success())
                {
                    bail!("HTTP {status} (expected 206)");
                }
                let mut stream = r.bytes_stream();
                let mut last_save = Instant::now();
                while let Some(chunk) = stream.next().await {
                    if sink.is_job_cancelled(mid) {
                        bail!("cancelled");
                    }
                    let chunk = chunk?;
                    let remaining = (end - cursor) as usize;
                    let slice = &chunk[..chunk.len().min(remaining)];
                    write_all_at_offset(&file, slice, cursor)?;
                    cursor += slice.len() as u64;
                    sink.inc(task_id, slice.len() as u64);
                    {
                        let mut st = state.lock().unwrap();
                        st.segs[idx].1 = cursor;
                        if last_save.elapsed() >= Duration::from_secs(2) {
                            let _ = file.sync_data();
                            let _ = std::fs::write(
                                &state_path,
                                serde_json::to_vec(&*st).unwrap_or_default(),
                            );
                            last_save = Instant::now();
                        }
                    }
                    if cursor >= end {
                        break;
                    }
                }
                file.sync_data()?;
                {
                    let st = state.lock().unwrap();
                    let _ =
                        std::fs::write(&state_path, serde_json::to_vec(&*st).unwrap_or_default());
                }
                if cursor < end {
                    bail!("short segment: {cursor}/{end}");
                }
                Ok(())
            }
            .await;

            match res {
                Ok(()) => return Ok(()),
                Err(e) => {
                    if sink.is_job_cancelled(mid) {
                        bail!("cancelled");
                    }
                    // Keep what arrived, so a later run resumes here rather than from zero.
                    if file.sync_data().is_ok() {
                        let st = state.lock().unwrap();
                        let _ = std::fs::write(&state_path, serde_json::to_vec(&*st).unwrap_or_default());
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("segment incomplete")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::NullSink;
    use crate::testserver::Server;

    fn client(segments: usize) -> Client {
        Client {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            segments,
        }
    }

    fn data(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    async fn get(c: &Client, s: &Server, dest: &Path, md5: Option<&str>) -> Result<u64> {
        c.download(&s.url("/book.kii"), dest, 1, None, md5, &NullSink).await
    }

    fn leftovers(dest: &Path) -> (bool, bool) {
        let p = |ext: &str| {
            let mut o = dest.as_os_str().to_os_string();
            o.push(ext);
            std::path::PathBuf::from(o).exists()
        };
        (p(".part"), p(".segstate"))
    }

    #[tokio::test]
    async fn downloads_and_checks_a_book() {
        let s = Server::start();
        let body = data(300_000, 1);
        s.put("/book.kii", &body);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let md5 = crate::checksum::md5_hex(&body);
        assert_eq!(get(&client(4), &s, &dest, Some(&md5)).await.unwrap(), 300_000);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(leftovers(&dest), (false, false));
    }

    #[tokio::test]
    async fn carries_on_after_dropped_connections() {
        let s = Server::start();
        let body = data(500_000, 2);
        s.put("/book.kii", &body);
        s.cut("/book.kii", 3, 100_000);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let md5 = crate::checksum::md5_hex(&body);
        get(&client(1), &s, &dest, Some(&md5)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        // Each retry continues where the last one stopped instead of starting over.
        let starts = s.gets("/book.kii");
        assert_eq!(starts.len(), 4);
        assert!(starts.windows(2).all(|w| w[1] > w[0]), "{starts:?}");
        assert_eq!(s.body_bytes(), 500_000);
    }

    #[tokio::test]
    async fn resumes_an_interrupted_download_later() {
        let s = Server::start();
        let body = data(400_000, 3);
        s.put("/book.kii", &body);
        // Every attempt is cut off early: the download gives up, keeping what it has.
        s.cut("/book.kii", 100, 20_000);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let md5 = crate::checksum::md5_hex(&body);
        assert!(get(&client(1), &s, &dest, Some(&md5)).await.is_err());
        assert!(!dest.exists());
        assert_eq!(leftovers(&dest), (true, true));

        // Next time (Otter restarted, line back): only the rest is fetched.
        s.cut("/book.kii", 0, 0);
        let before = s.body_bytes();
        get(&client(1), &s, &dest, Some(&md5)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(before > 0);
        assert_eq!(s.body_bytes() - before, 400_000 - before);
        assert_eq!(leftovers(&dest), (false, false));
    }

    #[tokio::test]
    async fn starts_over_when_the_file_changed_on_the_server() {
        let s = Server::start();
        s.put("/book.kii", &data(200_000, 4));
        s.cut("/book.kii", 100, 10_000);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        assert!(get(&client(1), &s, &dest, None).await.is_err());

        // Same size, new content: the half-downloaded old file must not be mixed in.
        let new = data(200_000, 99);
        s.put("/book.kii", &new);
        s.cut("/book.kii", 0, 0);
        let md5 = crate::checksum::md5_hex(&new);
        get(&client(1), &s, &dest, Some(&md5)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), new);
        assert_eq!(*s.gets("/book.kii").last().unwrap(), 0);
    }

    #[tokio::test]
    async fn rejects_a_corrupt_download_and_cleans_up() {
        let s = Server::start();
        s.put("/book.kii", &data(100_000, 5));
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let wrong = crate::checksum::md5_hex(b"something else");
        let err = get(&client(1), &s, &dest, Some(&wrong)).await.unwrap_err();
        assert!(format!("{err:#}").contains("MD5 mismatch"), "{err:#}");
        assert!(!dest.exists());
        assert_eq!(leftovers(&dest), (false, false));
    }

    #[tokio::test]
    async fn reuses_a_good_cached_copy_and_replaces_a_bad_one() {
        let s = Server::start();
        let body = data(120_000, 6);
        s.put("/book.kii", &body);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let md5 = crate::checksum::md5_hex(&body);
        get(&client(1), &s, &dest, Some(&md5)).await.unwrap();
        get(&client(1), &s, &dest, Some(&md5)).await.unwrap();
        assert_eq!(s.gets("/book.kii").len(), 1, "cached copy downloaded again");

        // A cached file damaged on disk is noticed and fetched again.
        let mut bad = body.clone();
        bad[5000] ^= 0xFF;
        std::fs::write(&dest, &bad).unwrap();
        get(&client(1), &s, &dest, None).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(s.gets("/book.kii").len(), 2);
    }

    #[tokio::test]
    async fn parallel_segments_survive_cuts() {
        let s = Server::start();
        let body = data(6 << 20, 7);
        s.put("/book.kii", &body);
        s.cut("/book.kii", 5, 300_000);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let md5 = crate::checksum::md5_hex(&body);
        get(&client(4), &s, &dest, Some(&md5)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(s.body_bytes(), 6 << 20);
    }

    #[tokio::test]
    async fn missing_file_is_an_error() {
        let s = Server::start();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.kii");
        let err = get(&client(1), &s, &dest, None).await.unwrap_err();
        assert!(format!("{err:#}").contains("not found"), "{err:#}");
        assert!(!dest.exists());
        assert_eq!(leftovers(&dest), (false, false));
    }
}
