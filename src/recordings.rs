//! Backup library for the pen's own recordings (`record/`, `diyrecord/`).
//!
//! Recordings exist only on the pen, and a child can delete one with a few
//! taps. The library is a plain folder (default `Documents/Otter Recordings`)
//! with the files laid out as on the pen, plus `otter-recordings.json`, an
//! index of what is backed up. Checking a pen only lists names, sizes and
//! dates there and compares them with the index; contents are read only when
//! a file is actually copied. Nothing is ever deleted from the library, and a
//! file that comes back under a reused name is kept next to the old one.

use crate::pen::{Pen, find_ci};
use crate::progress::{Phase, ProgressSink};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const INDEX_FILE: &str = "otter-recordings.json";

/// A recording in the library.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Name of the pen it came from (or "imported").
    pub pen: String,
    /// Where it lives on the pen, '/'-separated: "record/REC0001.WAV".
    pub rel: String,
    /// Where it lives in the library, '/'-separated, relative to the library root.
    pub file: String,
    pub size: u64,
    /// Modification time on the pen, Unix seconds.
    pub mtime: i64,
    pub sha256: String,
    /// When it was backed up or imported (RFC 3339).
    pub added: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    entries: Vec<Entry>,
}

/// A recording on the pen, from a directory listing only.
#[derive(Debug, Clone)]
pub struct PenRec {
    pub rel: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
}

impl PenRec {
    /// "record" or "diyrecord".
    pub fn kind(&self) -> &str {
        self.rel.split('/').next().unwrap_or("")
    }
}

/// Lists the pen's recordings (names, sizes, dates; no file contents).
pub fn scan_pen(pen: &Pen) -> Vec<PenRec> {
    pen.recordings()
        .into_iter()
        .filter_map(|(tag, path, size)| {
            let base = if tag == "record" { pen.record_dir() } else { pen.diyrecord_dir() };
            let sub = path.strip_prefix(&base).ok()?;
            let rel = std::iter::once(tag)
                .chain(sub.components().map(|c| c.as_os_str().to_string_lossy().into_owned()))
                .collect::<Vec<_>>()
                .join("/");
            let mtime = fs::metadata(&path).ok().map(|m| mtime_of(&m)).unwrap_or(0);
            Some(PenRec { rel, path, size, mtime })
        })
        .collect()
}

/// Name used when a pen has no PenId and its volume serial cannot be read.
pub const UNKNOWN_PEN: &str = "pen";

/// A stable name for the pen: its PenId when it has one, else its FAT volume serial
/// ("D6CD-9DA1"; a volume UUID on macOS), else "pen".
pub fn pen_name(pen: &Pen) -> String {
    if let Some(id) = pen
        .settings()
        .ok()
        .and_then(|s| s.values.get("PenId").cloned())
        .filter(|v| !v.trim().is_empty())
    {
        return sanitize(&id);
    }
    if let Some(id) = volume_id(&pen.root) {
        return sanitize(&id);
    }
    let last = pen
        .root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if looks_like_volume_id(&last) { last } else { UNKNOWN_PEN.into() }
}

fn looks_like_volume_id(s: &str) -> bool {
    s.len() == 9
        && s.as_bytes()[4] == b'-'
        && s.chars().filter(|c| *c != '-').all(|c| c.is_ascii_hexdigit())
}

/// The FAT volume serial of the file system mounted at `root`.
#[cfg(target_os = "linux")]
fn volume_id(root: &Path) -> Option<String> {
    let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
    let dev = mounts.lines().find_map(|l| {
        let mut it = l.split(' ');
        let dev = it.next()?;
        let mp = crate::pen::unescape_mount(it.next()?);
        (Path::new(&mp) == root).then(|| fs::canonicalize(dev).ok()).flatten()
    })?;
    fs::read_dir("/dev/disk/by-uuid").ok()?.flatten().find_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        (looks_like_volume_id(&name) && fs::canonicalize(e.path()).ok()? == dev).then_some(name)
    })
}

#[cfg(windows)]
fn volume_id(root: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
    }
    let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    if wide.last() != Some(&(b'\\' as u16)) {
        wide.push(b'\\' as u16);
    }
    wide.push(0);
    let mut serial = 0u32;
    // SAFETY: `wide` is NUL-terminated; unused out-buffers are null with length 0.
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    (ok != 0 && serial != 0).then(|| format!("{:04X}-{:04X}", serial >> 16, serial & 0xFFFF))
}

/// macOS hides the FAT serial from normal users; its volume UUID is stable per volume.
#[cfg(target_os = "macos")]
fn volume_id(root: &Path) -> Option<String> {
    let out = std::process::Command::new("diskutil").arg("info").arg(root).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let v = l.trim().strip_prefix("Volume UUID:")?.trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn volume_id(_root: &Path) -> Option<String> {
    None
}

/// Recordings this pen had that are gone from it now, newest version per place. Empty for a
/// pen without a stable name, which could be any pen.
pub fn gone<'a>(entries: &'a [Entry], pen: &str, recs: &[PenRec]) -> Vec<&'a Entry> {
    if pen == UNKNOWN_PEN {
        return vec![];
    }
    let mut newest: std::collections::BTreeMap<String, &Entry> = Default::default();
    for e in entries.iter().filter(|e| e.pen == pen) {
        let key = e.rel.to_lowercase();
        if recs.iter().any(|r| r.rel.to_lowercase() == key) {
            continue;
        }
        let slot = newest.entry(key).or_insert(e);
        if (e.mtime, &e.added) > (slot.mtime, &slot.added) {
            *slot = e;
        }
    }
    newest.into_values().collect()
}

/// A backup was made here before (its index exists).
pub fn library_exists(dir: &Path) -> bool {
    dir.join(INDEX_FILE).is_file()
}

fn sanitize(s: &str) -> String {
    let t: String = s
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if t.is_empty() { "pen".into() } else { t }
}

fn mtime_of(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Keeps a copy's date equal to the original's (best effort).
fn set_mtime(path: &Path, secs: i64) {
    if secs <= 0 {
        return;
    }
    let t = UNIX_EPOCH + std::time::Duration::from_secs(secs as u64);
    if let Ok(f) = fs::File::options().write(true).open(path) {
        let _ = f.set_modified(t);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn default_dir() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Otter Recordings")
}

pub struct Library {
    root: PathBuf,
    index: Index,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub copied: usize,
    /// Already there with the same content (nothing written).
    pub unchanged: usize,
    /// Not written because a different file is in the way (restore without replace).
    pub conflicts: Vec<String>,
    pub failed: Vec<String>,
}

impl Outcome {
    pub fn summary(&self, verb: &str) -> String {
        let mut s = format!("{} {verb}", self.copied);
        if self.unchanged > 0 {
            s.push_str(&format!(", {} already there", self.unchanged));
        }
        if !self.conflicts.is_empty() {
            s.push_str(&format!(
                ", {} skipped (a different file has that name: {})",
                self.conflicts.len(),
                self.conflicts.join(", ")
            ));
        }
        if !self.failed.is_empty() {
            s.push_str(&format!(", {} failed: {}", self.failed.len(), self.failed.join("; ")));
        }
        s
    }
}

impl Library {
    /// Opens (or starts) the library in `root`; the folder is created on first write.
    pub fn open(root: &Path) -> Result<Library> {
        let index = match fs::read(root.join(INDEX_FILE)) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("reading {}", root.join(INDEX_FILE).display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Index::default(),
            Err(e) => return Err(e).context("reading the recordings index"),
        };
        Ok(Library { root: root.to_path_buf(), index })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    pub fn path_of(&self, e: &Entry) -> PathBuf {
        e.file.split('/').fold(self.root.clone(), |p, part| p.join(part))
    }

    /// Whether this pen file (same pen, place, size and date) is backed up.
    pub fn has(&self, pen: &str, r: &PenRec) -> bool {
        self.index
            .entries
            .iter()
            .any(|e| e.pen == pen && e.rel == r.rel && e.size == r.size && e.mtime == r.mtime)
    }

    /// Recordings on the pen that are not backed up yet.
    pub fn missing<'a>(&self, pen: &str, recs: &'a [PenRec]) -> Vec<&'a PenRec> {
        recs.iter().filter(|r| !self.has(pen, r)).collect()
    }

    fn save(&mut self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("creating {}", self.root.display()))?;
        self.index.version = 1;
        let tmp = self.root.join(format!("{INDEX_FILE}.part"));
        fs::write(&tmp, serde_json::to_vec_pretty(&self.index)?)?;
        fs::rename(&tmp, self.root.join(INDEX_FILE))?;
        Ok(())
    }

    /// Stores `bytes` under `want` (library-relative), or under a numbered
    /// name when a different file already has that name. Returns the name used.
    fn store(&self, want: &str, bytes: &[u8], mtime: i64) -> Result<String> {
        let (stem, ext) = match want.rsplit_once('.') {
            Some((s, e)) if !s.ends_with('/') => (s.to_string(), format!(".{e}")),
            _ => (want.to_string(), String::new()),
        };
        let mut name = want.to_string();
        for n in 2.. {
            let path = name.split('/').fold(self.root.clone(), |p, part| p.join(part));
            if !path.exists() {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let tmp = path.with_extension("otterpart");
                fs::write(&tmp, bytes)?;
                fs::rename(&tmp, &path)?;
                set_mtime(&path, mtime);
                return Ok(name);
            }
            name = format!("{stem} ({n}){ext}");
        }
        unreachable!()
    }

    fn add_entry(&mut self, pen: &str, rel: &str, bytes: &[u8], mtime: i64) -> Result<bool> {
        let sha = sha256_hex(bytes);
        // The same recording already stored (any pen, any name): only note where it came from.
        let file = match self.index.entries.iter().find(|e| e.sha256 == sha) {
            Some(e) => {
                if e.pen == pen && e.rel == rel && e.mtime == mtime {
                    return Ok(false);
                }
                e.file.clone()
            }
            None => self.store(&format!("{pen}/{rel}"), bytes, mtime)?,
        };
        let copied = !self.index.entries.iter().any(|e| e.file == file);
        self.index.entries.push(Entry {
            pen: pen.into(),
            rel: rel.into(),
            file,
            size: bytes.len() as u64,
            mtime,
            sha256: sha,
            added: chrono::Local::now().to_rfc3339(),
        });
        Ok(copied)
    }

    /// Copies the given pen recordings into the library.
    pub fn backup(&mut self, pen: &str, recs: &[PenRec], sink: &dyn ProgressSink) -> Result<Outcome> {
        let total: u64 = recs.iter().map(|r| r.size).sum();
        let id = sink.start(format!("Backing up {} recording(s)", recs.len()), total, Phase::Verifying, None);
        let mut out = Outcome::default();
        for r in recs {
            if self.has(pen, r) {
                out.unchanged += 1;
                sink.inc(id, r.size);
                continue;
            }
            match fs::read(&r.path) {
                Ok(bytes) => match self.add_entry(pen, &r.rel, &bytes, r.mtime) {
                    Ok(true) => out.copied += 1,
                    Ok(false) => out.unchanged += 1,
                    Err(e) => out.failed.push(format!("{}: {e:#}", r.rel)),
                },
                Err(e) => out.failed.push(format!("{}: {e}", r.rel)),
            }
            sink.inc(id, r.size);
        }
        self.save()?;
        crate::diag::info(format!("recordings backup from {pen}: {}", out.summary("copied")));
        sink.finish(id, out.failed.is_empty(), out.summary("backed up"));
        Ok(out)
    }

    /// Adds audio files from anywhere (e.g. an old backup) to the library,
    /// to be restored into the pen's record/ folder.
    pub fn import(&mut self, files: &[PathBuf]) -> Result<Outcome> {
        let mut out = Outcome::default();
        for f in files {
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let res = fs::read(f).map_err(anyhow::Error::from).and_then(|bytes| {
                let mtime = fs::metadata(f).map(|m| mtime_of(&m)).unwrap_or(0);
                self.add_entry("imported", &format!("record/{name}"), &bytes, mtime)
            });
            match res {
                Ok(true) => out.copied += 1,
                Ok(false) => out.unchanged += 1,
                Err(e) => out.failed.push(format!("{name}: {e:#}")),
            }
        }
        self.save()?;
        crate::diag::info(format!("recordings import: {}", out.summary("imported")));
        Ok(out)
    }

    /// Copies library recordings back to where they were on the pen (verified,
    /// with retries). A different file already at that place is left alone
    /// unless `replace` is set.
    pub fn restore(&self, pen: &Pen, entries: &[Entry], replace: bool, sink: &dyn ProgressSink) -> Result<Outcome> {
        let mut out = Outcome::default();
        for e in entries {
            let src = self.path_of(e);
            if !src.is_file() {
                out.failed.push(format!("{}: missing in the library folder", e.file));
                continue;
            }
            let mut parts: Vec<&str> = e.rel.split('/').collect();
            let Some(name) = parts.pop() else { continue };
            let dir = parts.iter().fold(pen.root.clone(), |p, part| find_ci(&p, part));
            let dest = find_ci(&dir, name);
            if let Ok(m) = fs::metadata(&dest) {
                let same = m.len() == e.size
                    && fs::read(&dest).map(|b| sha256_hex(&b) == e.sha256).unwrap_or(false);
                if same {
                    out.unchanged += 1;
                    continue;
                }
                if !replace {
                    out.conflicts.push(e.rel.clone());
                    continue;
                }
            }
            if let Err(err) = fs::create_dir_all(&dir) {
                out.failed.push(format!("{}: {err}", e.rel));
                continue;
            }
            let id = sink.start(format!("Restore {}", e.rel), e.size, Phase::WritingToPen, None);
            let lock = crate::pen::write_lock(&pen.root);
            let copied = crate::sync::copy_to_pen(&src, &dest, id, None, sink);
            drop(lock);
            match copied {
                Ok(()) => {
                    set_mtime(&dest, e.mtime);
                    sink.finish(id, true, "restored to pen".to_string());
                    out.copied += 1;
                }
                Err(err) => {
                    sink.finish(id, false, format!("{err:#}"));
                    out.failed.push(format!("{}: {err:#}", e.rel));
                }
            }
        }
        crate::diag::info(format!("recordings restore: {}", out.summary("restored")));
        if out.copied == 0 && !out.failed.is_empty() && out.unchanged == 0 && out.conflicts.is_empty() {
            bail!("{}", out.summary("restored"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::NullSink;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("otter-rec-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn rec(dir: &Path, rel: &str, content: &[u8], mtime: i64) -> PenRec {
        let path = rel.split('/').fold(dir.to_path_buf(), |p, s| p.join(s));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        PenRec { rel: rel.into(), path, size: content.len() as u64, mtime }
    }

    #[test]
    fn backup_is_incremental_and_keeps_reused_names() {
        let pen_dir = tmpdir("pen");
        let lib_dir = tmpdir("lib");
        let mut lib = Library::open(&lib_dir).unwrap();
        let a = rec(&pen_dir, "record/REC0001.WAV", b"first", 100);
        let out = lib.backup("P1", std::slice::from_ref(&a), &NullSink).unwrap();
        assert_eq!(out.copied, 1);

        // Unchanged pen: nothing new.
        let lib = Library::open(&lib_dir).unwrap();
        assert!(lib.missing("P1", std::slice::from_ref(&a)).is_empty());

        // Deleted and re-recorded under the same name: both kept.
        let mut lib = Library::open(&lib_dir).unwrap();
        let b = rec(&pen_dir, "record/REC0001.WAV", b"second take", 200);
        assert_eq!(lib.missing("P1", std::slice::from_ref(&b)).len(), 1);
        let out = lib.backup("P1", std::slice::from_ref(&b), &NullSink).unwrap();
        assert_eq!(out.copied, 1);
        assert_eq!(fs::read(lib_dir.join("P1/record/REC0001.WAV")).unwrap(), b"first");
        assert_eq!(fs::read(lib_dir.join("P1/record/REC0001 (2).WAV")).unwrap(), b"second take");
        assert_eq!(lib.entries().len(), 2);

        let _ = fs::remove_dir_all(&pen_dir);
        let _ = fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn finds_recordings_deleted_on_the_pen() {
        let pen_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let mut lib = Library::open(lib_dir.path()).unwrap();
        let a = rec(pen_dir.path(), "record/REC0001.WAV", b"one", 100);
        let b = rec(pen_dir.path(), "diyrecord/DIY0001.WAV", b"two", 100);
        lib.backup("P1", &[a.clone(), b.clone()], &NullSink).unwrap();
        assert!(library_exists(lib_dir.path()));

        // Everything still on the pen (FAT may report another case).
        let mut upper = b.clone();
        upper.rel = "diyrecord/diy0001.wav".into();
        assert!(gone(lib.entries(), "P1", &[a.clone(), upper]).is_empty());

        // One deleted on the pen.
        let left = [a.clone()];
        let g = gone(lib.entries(), "P1", &left);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].rel, "diyrecord/DIY0001.WAV");

        // Another pen, or a pen without a stable name, is never compared.
        assert!(gone(lib.entries(), "P2", &left).is_empty());
        assert!(gone(lib.entries(), UNKNOWN_PEN, &left).is_empty());
    }

    #[test]
    fn offers_the_newest_version_of_a_deleted_recording() {
        let pen_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let mut lib = Library::open(lib_dir.path()).unwrap();
        let old = rec(pen_dir.path(), "record/REC0001.WAV", b"old", 100);
        lib.backup("P1", &[old], &NullSink).unwrap();
        let new = rec(pen_dir.path(), "record/REC0001.WAV", b"new take", 200);
        lib.backup("P1", &[new], &NullSink).unwrap();

        let g = gone(lib.entries(), "P1", &[]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].mtime, 200);
        assert_eq!(fs::read(lib.path_of(g[0])).unwrap(), b"new take");
    }
}
