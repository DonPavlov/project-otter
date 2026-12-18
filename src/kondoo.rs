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
    crate::netcache::daily("kondoo", refresh, || async {
        let (items, failed) = fetch_catalog(api).await?;
        if failed > 0 && items.is_empty() {
            bail!("no Kondoo zip could be read");
        }
        Ok(items)
    })
    .await
}

/// Items that could be read, and how many zips failed.
async fn fetch_catalog(api: &Client) -> Result<(Vec<Item>, usize)> {
    let links = scrape(api).await?;
    let res =
        futures_util::future::join_all(links.iter().map(|(u, m, t)| inspect(api, u, m, t))).await;
    let mut out = vec![];
    let mut failed = 0;
    for (r, (u, _, _)) in res.into_iter().zip(&links) {
        match r {
            Ok(i) => out.push(i),
            Err(e) => {
                failed += 1;
                eprintln!("  warning: {u}: {e:#}");
            }
        }
    }
    Ok((out, failed))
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
/// A book downloaded, unpacked and CRC-checked in the cache, ready for the pen.
pub struct Prepared {
    item: Item,
    zip_path: std::path::PathBuf,
    extract_dir: std::path::PathBuf,
    extracted_files: Vec<(std::path::PathBuf, String)>,
}

/// `install`, downloading and unpacking in `cache`.
#[cfg(test)]
async fn install_in(
    pen: &Pen,
    api: &Client,
    item: &Item,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
    cache: std::path::PathBuf,
) -> Result<()> {
    let ready = prepare(api, item, sink.clone(), &cache).await?;
    let pen = pen.clone();
    tokio::task::spawn_blocking(move || write_prepared(&pen, ready, keep_cache, sink.as_ref())).await?
}

/// Download, unpack and verify locally (no pen involved, so several can run at once).
pub async fn prepare(api: &Client, item: &Item, sink: Arc<dyn ProgressSink>, cache: &std::path::Path) -> Result<Prepared> {
    let lm_hash = crc32fast::hash(item.last_modified.as_bytes());
    let zip_path = cache.join(format!("kondoo_{}_{lm_hash:08x}.zip", item.mid));
    let dl_id = sink.start(
        format!("Downloading {}", item.title),
        item.zip_len,
        Phase::Connecting,
        url_host(&item.url),
    );
    let open = crate::progress::Unfinished::new(&sink, dl_id);
    let got = api
        .download(
            &item.url,
            &zip_path,
            dl_id,
            Some(&item.mid),
            None,
            sink.as_ref(),
        )
        .await;
    open.done();
    match got {
        Ok(_) => sink.finish(dl_id, true, "downloaded"),
        Err(e) => {
            sink.finish(dl_id, false, format!("{e:#}"));
            return Err(e);
        }
    }

    let extract_dir = cache.join(format!("extract_{}", item.mid));
    let total: u64 = item.entries.iter().map(|e| e.size).sum();
    let zp = zip_path.clone();
    let title = item.title.clone();
    let mid_owned = item.mid.clone();
    let expected_entries = item.entries.clone();
    let sink_copy = sink.clone();
    let dir = extract_dir.clone();
    let extracted_files = tokio::task::spawn_blocking(move || -> Result<Vec<(std::path::PathBuf, String)>> {
        let extract_dir = dir;
        let _ = std::fs::remove_dir_all(&extract_dir);
        std::fs::create_dir_all(&extract_dir)?;

        // Extract & verify CRC32 locally on fast SSD.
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

        Ok(extracted_files)
    })
    .await??;
    Ok(Prepared { item: item.clone(), zip_path, extract_dir, extracted_files })
}

/// Streams a prepared book to the pen, one writer per pen at a time, then marks it done in TBD.TXT.
pub fn write_prepared(pen: &Pen, ready: Prepared, keep_cache: bool, sink: &dyn ProgressSink) -> Result<()> {
    let Prepared { item, zip_path, extract_dir, extracted_files } = ready;
    let (title, mid_owned) = (item.title.clone(), item.mid.clone());
    let book_dir = pen.book_dir();
    std::fs::create_dir_all(&book_dir)?;
    let sink_copy = sink;
    let _lock = crate::pen::write_lock(&pen.root);
    // Checked under the lock: other transfers may have filled the pen meanwhile. Old files stay
    // until each new one is renamed over them, so all new bytes must fit.
    let need: u64 = extracted_files.iter().filter_map(|(p, _)| p.metadata().ok()).map(|m| m.len()).sum::<u64>() + (8 << 20);
    if let Some((_, free)) = crate::pen::fs_space(&pen.root)
        && free < need
    {
        let _ = std::fs::remove_dir_all(&extract_dir);
        bail!("not enough space on the pen for {title}: need {}, free {}", crate::pen::human(need), crate::pen::human(free));
    }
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
            match crate::sync::copy_to_pen(src, &dest, pen_id, Some(&mid_owned), sink_copy) {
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
    copy_res?;
    pen.remove_from_tbd(&item.mid)?;
    if !keep_cache {
        let _ = std::fs::remove_file(&zip_path);
        let _ = std::fs::remove_file(crate::checksum::sidecar_path(&zip_path));
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    fn book_zip(files: &[(&str, &[u8])]) -> (Vec<u8>, Vec<Entry>) {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        let mut entries = vec![];
        for (name, body) in files {
            z.start_file(format!("Book/{name}"), opts).unwrap();
            z.write_all(body).unwrap();
            entries.push(Entry { name: name.to_string(), crc: crc32fast::hash(body), size: body.len() as u64 });
        }
        (z.finish().unwrap().into_inner(), entries)
    }

    fn setup(zip: &[u8], entries: Vec<Entry>) -> (crate::testserver::Server, tempfile::TempDir, Pen, Item) {
        let s = crate::testserver::Server::start();
        s.put("/book.zip", zip);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("configure")).unwrap();
        std::fs::write(dir.path().join("configure/settings.ini"), "firmwareVersion=1\r\n").unwrap();
        std::fs::write(dir.path().join("configure/TBD.TXT"), "MID=7001\r\n").unwrap();
        let pen = Pen::open(dir.path().to_path_buf()).unwrap();
        let item = Item {
            mid: "07001".into(),
            title: "Adventskalender".into(),
            url: s.url("/book.zip"),
            zip_len: zip.len() as u64,
            last_modified: "Mon, 01 Dec 2026 10:00:00 GMT".into(),
            entries,
        };
        (s, dir, pen, item)
    }

    fn client() -> Client {
        Client { http: reqwest::Client::builder().no_proxy().build().unwrap(), segments: 1 }
    }

    #[tokio::test]
    async fn installs_a_kondoo_book_over_a_flaky_line() {
        let kii: Vec<u8> = (0..800_000u32).map(|i| (i % 251) as u8).collect();
        let (zip, entries) = book_zip(&[("07001_de.kii", &kii), ("07001_de.png", b"png"), ("07001_de.txt", b"Name: A\r\n")]);
        let (s, _dir, pen, item) = setup(&zip, entries);
        s.cut("/book.zip", 2, 100_000);
        let cache = tempfile::tempdir().unwrap();
        install_in(&pen, &client(), &item, false, Arc::new(crate::progress::NullSink), cache.path().into())
            .await
            .unwrap();
        assert_eq!(std::fs::read(pen.book_dir().join("07001_de.kii")).unwrap(), kii);
        assert_eq!(pen.books().unwrap().len(), 1);
        assert!(pen.tbd().is_empty());
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_zip_that_does_not_match_kondoos_list_is_not_installed() {
        let (zip, mut entries) = book_zip(&[("07001_de.kii", b"kii data"), ("07001_de.txt", b"Name: A\r\n")]);
        entries[0].crc ^= 1;
        let (_s, _dir, pen, item) = setup(&zip, entries);
        let cache = tempfile::tempdir().unwrap();
        let err = install_in(&pen, &client(), &item, true, Arc::new(crate::progress::NullSink), cache.path().into())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("CRC/size mismatch"), "{err:#}");
        assert_eq!(std::fs::read_dir(pen.book_dir()).map(|d| d.count()).unwrap_or(0), 0);
        assert_eq!(pen.tbd(), ["07001"]);
        // The bad zip is dropped, so the next try downloads it again.
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
    }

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
