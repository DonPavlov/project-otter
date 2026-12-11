//! Book files published by Kondoo Verlag as zips on https://kondoo-verlag.de/download-bookii/.
//! Each zip holds <MID>_<area>.{kii,png,txt} plus __MACOSX junk, which is skipped.

use crate::api::Client;
use crate::pen::{Pen, human, mid5};
use crate::progress::{Phase, ProgressSink, TaskId, url_host};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

pub const PAGE: &str = "https://kondoo-verlag.de/download-bookii/";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub crc: u32,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub mid: String,
    pub title: String,
    pub url: String,
    pub zip_len: u64,
    pub last_modified: String,
    pub entries: Vec<Entry>,
}

impl Item {
    pub fn kii(&self) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.name.to_lowercase().ends_with(".kii"))
    }
}

/// Zip links and their titles from the download page; one zip can be listed several times.
pub async fn scrape(api: &Client) -> Result<Vec<(String, String, String)>> {
    let html = api
        .http
        .get(PAGE)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let re = regex::Regex::new(
        r#"(?s)<a[^>]+href="(https://kondoo-verlag\.de/wp-content/uploads/bookii-files/(\d+)_[a-z]+\.zip)"[^>]*>(.*?)</a>"#,
    )?;
    let tag = regex::Regex::new(r"<[^>]+>")?;
    let mut out: Vec<(String, String, String)> = vec![];
    for c in re.captures_iter(&html) {
        let url = c[1].to_string();
        let mid = mid5(&c[2]);
        let text = tag.replace_all(&c[3], " ");
        let text = decode_entities(&text.split_whitespace().collect::<Vec<_>>().join(" "));
        let title = clean_title(&text);
        match out.iter_mut().find(|(u, _, _)| *u == url) {
            Some(e) => {
                e.2.push_str(" / ");
                e.2.push_str(&title)
            }
            None => out.push((url, mid, title)),
        }
    }
    if out.is_empty() {
        bail!("no book zips found on {PAGE}; the page layout may have changed");
    }
    Ok(out)
}

/// Link text minus the page's button and badge ("Jetzt downloaden", "Neu"), in any order.
fn clean_title(text: &str) -> String {
    let mut t = text.trim();
    loop {
        let before = t;
        for suffix in ["Jetzt downloaden", "Neu"] {
            t = t.strip_suffix(suffix).unwrap_or(t).trim_end();
        }
        if t == before {
            return t.to_string();
        }
    }
}

fn decode_entities(s: &str) -> String {
    s.replace("&#8222;", "„")
        .replace("&#8220;", "“")
        .replace("&#8230;", "…")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&#8211;", "–")
        .replace("&nbsp;", " ")
}

async fn range(api: &Client, url: &str, spec: &str) -> Result<Vec<u8>> {
    let r = api
        .http
        .get(url)
        .header(reqwest::header::RANGE, spec)
        .send()
        .await?;
    if r.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        bail!("{url}: server ignored range request (HTTP {})", r.status());
    }
    Ok(r.bytes().await?.to_vec())
}

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}

/// Extracts a safe single book filename from a ZIP entry path, blocking zip-slip on Unix & Windows.
fn safe_zip_basename(name: &str) -> Option<String> {
    if name.starts_with("__MACOSX")
        || name.ends_with('/')
        || name.ends_with('\\')
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.contains('\0')
        || name.contains(':')
        || name.split(['/', '\\']).any(|seg| seg == "..")
    {
        return None;
    }
    let base = name.rsplit(['/', '\\']).next()?;
    if base.is_empty() || base.starts_with('.') || !is_valid_book_filename(base) {
        return None;
    }
    let mut comps = Path::new(base).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Some(base.to_string()),
        _ => None,
    }
}

fn is_valid_book_filename(base: &str) -> bool {
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return false;
    };
    if !matches!(ext.to_ascii_lowercase().as_str(), "kii" | "png" | "txt") {
        return false;
    }
    let Some((mid, area)) = stem.split_once('_') else {
        return false;
    };
    (1..=5).contains(&mid.len())
        && mid.chars().all(|c| c.is_ascii_digit())
        && (2..=8).contains(&area.len())
        && area.chars().all(|c| c.is_ascii_alphabetic())
}

/// Parses ZIP central directory records and filters out __MACOSX/hidden junk.
pub fn parse_central_directory(cd: &[u8]) -> Vec<Entry> {
    let mut entries = vec![];
    let mut p = 0;
    while p + 46 <= cd.len() && cd[p..p + 4] == [0x50, 0x4b, 0x01, 0x02] {
        let crc = le32(cd, p + 16) as u32;
        let size = le32(cd, p + 24);
        let (n, e, c) = (
            le16(cd, p + 28) as usize,
            le16(cd, p + 30) as usize,
            le16(cd, p + 32) as usize,
        );
        if p + 46 + n > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[p + 46..p + 46 + n]).to_string();
        if let Some(base) = safe_zip_basename(&name) {
            entries.push(Entry {
                name: base,
                crc,
                size,
            });
        }
        p += 46 + n + e + c;
    }
    entries
}

/// Reads only the zip's central directory: size, CRC and name of every member.
pub async fn inspect(api: &Client, url: &str, mid: &str, title: &str) -> Result<Item> {
    let head = api.http.head(url).send().await?.error_for_status()?;
    let len: u64 = head
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .context("no Content-Length")?;
    let last_modified = head
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let tail_len = len.min(65_557);
    let tail = range(api, url, &format!("bytes=-{tail_len}")).await?;
    let eocd = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .context("zip end record not found")?;
    let cd_size = le32(&tail, eocd + 12);
    let cd_off = le32(&tail, eocd + 16);
    if cd_size == 0
        || cd_size == 0xFFFF_FFFF
        || cd_off == 0xFFFF_FFFF
        || cd_off.checked_add(cd_size).is_none_or(|e| e > len)
    {
        bail!(
            "{url}: invalid or unsupported ZIP64 central directory bounds (off={cd_off}, size={cd_size}, len={len})"
        );
    }
    let tail_start = len.saturating_sub(tail.len() as u64);
    let cd = if cd_off >= tail_start {
        let s = (cd_off - tail_start) as usize;
        let end = s.saturating_add(cd_size as usize).min(tail.len());
        if s >= tail.len() || s >= end {
            bail!("{url}: central directory offset outside tail buffer");
        }
        tail[s..end].to_vec()
    } else {
        range(
            api,
            url,
            &format!("bytes={}-{}", cd_off, cd_off + cd_size - 1),
        )
        .await?
    };
    let entries = parse_central_directory(&cd);
    Ok(Item {
        mid: mid.into(),
        title: title.into(),
        url: url.into(),
        zip_len: len,
        last_modified,
        entries,
    })
}

/// Kondoo's zips with their member sizes and CRCs, read from the site at most once a day.
pub async fn catalog(api: &Client, refresh: bool) -> Result<Vec<Item>> {
    crate::netcache::daily("kondoo", refresh, || fetch_catalog(api)).await
}

async fn fetch_catalog(api: &Client) -> Result<Vec<Item>> {
    let links = scrape(api).await?;
    let res =
        futures_util::future::join_all(links.iter().map(|(u, m, t)| inspect(api, u, m, t))).await;
    let mut out = vec![];
    for (r, (u, _, _)) in res.into_iter().zip(&links) {
        match r {
            Ok(i) => out.push(i),
            Err(e) => eprintln!("  warning: {u}: {e:#}"),
        }
    }
    Ok(out)
}

pub fn crc_of(
    path: &Path,
    task_id: Option<TaskId>,
    sink: Option<&dyn ProgressSink>,
) -> Result<u32> {
    let mut f = std::fs::File::open(path)?;
    let mut h = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 4 << 20];
    loop {
        if let Some(s) = sink
            && s.is_cancelled()
        {
            bail!("cancelled");
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        if let (Some(id), Some(s)) = (task_id, sink) {
            s.inc(id, n as u64);
        }
    }
    Ok(h.finalize())
}

/// Why `item` should be installed, or None when the pen copy matches.
pub fn status(
    pen: &Pen,
    item: &Item,
    verify: bool,
    sink: Option<&dyn ProgressSink>,
) -> Result<Option<String>> {
    let Some(kii) = item.kii() else {
        return Ok(Some("zip has no .kii (skipped)".into()));
    };
    let dest = pen.book_dir().join(&kii.name);
    let Ok(md) = std::fs::metadata(&dest) else {
        return Ok(Some("not on pen".into()));
    };
    if md.len() != kii.size {
        return Ok(Some(format!(
            "differs ({} on pen, {} at Kondoo)",
            human(md.len()),
            human(kii.size)
        )));
    }
    if verify {
        let task_id = sink.map(|s| {
            s.start(
                format!("verify {}", kii.name),
                md.len(),
                Phase::Verifying,
                None,
            )
        });
        let crc = crc_of(&dest, task_id, sink);
        if let (Some(id), Some(s)) = (task_id, sink) {
            match &crc {
                Ok(_) => s.finish(id, true, "verified"),
                Err(e) => s.finish(id, false, format!("{e:#}")),
            }
        }
        if crc? != kii.crc {
            return Ok(Some("same size, different content (CRC)".into()));
        }
    }
    for e in &item.entries {
        if !pen.book_dir().join(&e.name).exists() {
            return Ok(Some(format!("{} missing", e.name)));
        }
    }
    Ok(None)
}

/// Downloads the zip to cache, extracts and CRC32-verifies locally on SSD first,
/// then streams verified files cleanly to the pen without stalling on USB flash.
pub async fn install(
    pen: &Pen,
    api: &Client,
    item: &Item,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
) -> Result<()> {
    let cache = crate::sync::cache_dir();
    let lm_hash = crc32fast::hash(item.last_modified.as_bytes());
    let zip_path = cache.join(format!("kondoo_{}_{lm_hash:08x}.zip", item.mid));
    let dl_id = sink.start(
        format!("Downloading {}", item.title),
        item.zip_len,
        Phase::Connecting,
        url_host(&item.url),
    );
    match api
        .download(
            &item.url,
            &zip_path,
            dl_id,
            Some(&item.mid),
            None,
            sink.as_ref(),
        )
        .await
    {
        Ok(_) => sink.finish(dl_id, true, "downloaded"),
        Err(e) => {
            sink.finish(dl_id, false, format!("{e:#}"));
            return Err(e);
        }
    }

    let book_dir = pen.book_dir();
    std::fs::create_dir_all(&book_dir)?;
    let extract_dir = cache.join(format!("extract_{}", item.mid));
    let total: u64 = item.entries.iter().map(|e| e.size).sum();
    let zp = zip_path.clone();
    let title = item.title.clone();
    let mid_owned = item.mid.clone();
    let expected_entries = item.entries.clone();
    let sink_copy = sink.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let _ = std::fs::remove_dir_all(&extract_dir);
        std::fs::create_dir_all(&extract_dir)?;

        // Stage 1: extract & verify CRC32 locally on fast SSD.
        let ext_id = sink_copy.start(
            format!("Unpacking {title}"),
            total,
            Phase::ExtractingZip,
            None,
        );
        let mut extracted_files: Vec<(std::path::PathBuf, String)> = vec![];
        let ext_res: Result<()> = (|| {
            let mut z = zip::ZipArchive::new(std::fs::File::open(&zp)?)?;
            for i in 0..z.len() {
                if sink_copy.is_job_cancelled(Some(&mid_owned)) {
                    bail!("cancelled");
                }
                let mut f = z.by_index(i)?;
                let name = f.name()?.to_string();
                let Some(base) = safe_zip_basename(&name) else {
                    continue;
                };
                if !is_valid_book_filename(&base) {
                    continue;
                }
                let local_out = extract_dir.join(&base);
                let mut w = std::fs::File::create(&local_out)?;
                let mut crc = crc32fast::Hasher::new();
                let mut written = 0u64;
                let mut buf = vec![0u8; 2 << 20];
                loop {
                    if sink_copy.is_job_cancelled(Some(&mid_owned)) {
                        bail!("cancelled");
                    }
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    crc.update(&buf[..n]);
                    w.write_all(&buf[..n])?;
                    written += n as u64;
                    sink_copy.inc(ext_id, n as u64);
                }
                w.flush()?;
                drop(w);
                sink_copy.set_phase(ext_id, Phase::Verifying);
                let actual_crc = crc.finalize();
                if let Some(exp) = expected_entries.iter().find(|e| e.name == base)
                    && (actual_crc != exp.crc || written != exp.size)
                {
                    crate::netcache::invalidate("kondoo");
                    bail!(
                        "CRC/size mismatch for {base}: got crc={actual_crc:08x} len={written}, expected {:08x}/{}",
                        exp.crc,
                        exp.size
                    );
                }
                extracted_files.push((local_out, base));
                sink_copy.set_phase(ext_id, Phase::ExtractingZip);
            }
            Ok(())
        })();
        match &ext_res {
            Ok(()) => sink_copy.finish(ext_id, true, "verified (CRC32 OK)"),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&extract_dir);
                if format!("{e:#}").contains("CRC/size mismatch") {
                    let _ = std::fs::remove_file(&zp);
                    let _ = std::fs::remove_file(crate::checksum::sidecar_path(&zp));
                }
                sink_copy.finish(ext_id, false, format!("{e:#}"));
                return Err(anyhow::anyhow!("{e:#}"));
            }
        }

        // Stage 2: stream verified files sequentially to pen with paced flushes.
        let copy_res: Result<()> = (|| {
            for (src, base) in &extracted_files {
                if sink_copy.is_job_cancelled(Some(&mid_owned)) {
                    bail!("cancelled");
                }
                let dest = book_dir.join(base);
                let label = if base.ends_with(".kii") {
                    format!("Copying {title} to the pen")
                } else if base.ends_with(".png") {
                    format!("Copying the cover of {title} to the pen")
                } else {
                    format!("Copying the book info of {title} to the pen")
                };
                let pen_id = sink_copy.start(label, 0, Phase::WritingToPen, None);
                match crate::sync::copy_to_pen(src, &dest, pen_id, Some(&mid_owned), sink_copy.as_ref()) {
                    Ok(()) => sink_copy.finish(pen_id, true, "written to pen"),
                    Err(e) => {
                        sink_copy.finish(pen_id, false, format!("{e:#}"));
                        return Err(e);
                    }
                }
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&extract_dir);
        copy_res
    })
    .await??;

    pen.remove_from_tbd(&item.mid)?;
    if !keep_cache {
        let _ = std::fs::remove_file(&zip_path);
        let _ = std::fs::remove_file(crate::checksum::sidecar_path(&zip_path));
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn clean_title_strips_button_and_badge_in_any_order() {
        assert_eq!(super::clean_title("BOOKii Liederbuch JESUS Jetzt downloaden Neu"), "BOOKii Liederbuch JESUS");
        assert_eq!(super::clean_title("Ramis größter Schatz Jetzt downloaden"), "Ramis größter Schatz");
        assert_eq!(super::clean_title("Hurra! Jetzt bin ich Schulkind!"), "Hurra! Jetzt bin ich Schulkind!");
    }
    use super::*;

    fn push_cd_entry(buf: &mut Vec<u8>, name: &str, crc: u32, size: u32) {
        buf.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        buf.extend_from_slice(&[0u8; 12]);
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&[0u8; 12]);
        buf.extend_from_slice(name.as_bytes());
    }

    #[test]
    fn skips_macosx_and_dot_entries() {
        let mut cd = Vec::new();
        push_cd_entry(&mut cd, "__MACOSX/._09540_en.kii", 0x1111, 100);
        push_cd_entry(&mut cd, "09540_en/.DS_Store", 0x2222, 50);
        push_cd_entry(&mut cd, "09540_en/09540_en.kii", 0xdeadbeef, 12345);
        push_cd_entry(&mut cd, "09540_en/09540_en.txt", 0x12345678, 200);
        let parsed = parse_central_directory(&cd);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "09540_en.kii");
        assert_eq!(parsed[0].crc, 0xdeadbeef);
        assert_eq!(parsed[0].size, 12345);
        assert_eq!(parsed[1].name, "09540_en.txt");
    }

    #[test]
    fn rejects_zip_slip_and_non_book_names() {
        assert_eq!(
            safe_zip_basename("09540_en/09540_en.kii").as_deref(),
            Some("09540_en.kii")
        );
        assert!(safe_zip_basename("..\\..\\evil.kii").is_none());
        assert!(safe_zip_basename("C:09540_en.kii").is_none());
        assert!(safe_zip_basename("foo/bar.exe").is_none());
        assert!(safe_zip_basename("09540_en/evil_name.kii").is_none());
        assert!(safe_zip_basename("../09540_en.kii").is_none());
    }
}
