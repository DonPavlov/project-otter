//! Planning and running transfers. Downloads run in parallel into a local cache;
//! a single writer streams finished files sequentially to the pen via .part + fsync + rename.

use crate::api::{Client, Media};
use crate::kondoo;
use crate::pen::{Book, Pen, human};
use crate::progress::{Phase, ProgressSink, TaskId, url_host};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Serializes final `.part` commit renames against concurrent book deletions.
pub static PEN_COMMIT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone)]
pub struct FileJob {
    pub url: String,
    pub dest: PathBuf,
    pub cache_name: String,
    pub expected_md5: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub label: String,
    pub reason: String,
    pub files: Vec<FileJob>,
    pub txt: Option<(PathBuf, String)>,
    pub tbd_mid: Option<String>,
    pub size: u64,
    pub replaces: Option<PathBuf>,
    pub delete_ext: Option<String>,
}

impl Job {
    /// The label without its leading MID ("09537 Title" -> "Title").
    pub fn title(&self) -> &str {
        match self.label.split_once(' ') {
            Some((mid, rest)) if mid.chars().all(|c| c.is_ascii_digit()) => rest,
            _ => &self.label,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub jobs: Vec<Job>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FullPlan {
    pub tess: Plan,
    pub kondoo: Vec<(kondoo::Item, String)>,
}

impl FullPlan {
    pub fn total_jobs(&self) -> usize {
        self.tess.jobs.len() + self.kondoo.len()
    }

    pub fn total_bytes(&self) -> u64 {
        self.tess.jobs.iter().map(|j| j.size).sum::<u64>()
            + self.kondoo.iter().map(|(i, _)| i.zip_len).sum::<u64>()
    }
}

pub fn cache_dir() -> PathBuf {
    let d = crate::paths::cache_dir();
    let _ = std::fs::create_dir_all(&d);
    d
}

fn book_job(
    m: &Media,
    version: i64,
    pen: &Pen,
    reason: String,
    size: u64,
    existing: Option<&Book>,
) -> Job {
    let mid = m.mid5();
    let base = pen.book_dir().join(format!("{mid}_{}", m.area));
    Job {
        label: format!("{mid} {}", m.title),
        reason,
        files: vec![
            FileJob {
                url: m.png_url(),
                dest: base.with_extension("png"),
                cache_name: format!("{mid}_v{version}_{}.png", m.area),
                expected_md5: m.thumb_md5.clone(),
            },
            FileJob {
                url: m.kii_url(version),
                dest: base.with_extension("kii"),
                cache_name: format!("{mid}_v{version}_{}.kii", m.area),
                expected_md5: m.file_md5.clone(),
            },
        ],
        txt: Some((base.with_extension("txt"), m.txt())),
        tbd_mid: Some(mid),
        size,
        replaces: existing.and_then(|b| b.kii_len.map(|_| b.path("kii"))),
        delete_ext: None,
    }
}

pub struct PlanOpts {
    pub software: bool,
    pub force: BTreeSet<String>,
    pub only: Option<BTreeSet<String>>,
    /// Ask the servers now instead of using today's cached listings.
    pub refresh: bool,
}

/// Decides whether a Tessloff book needs a download/update (ADR 0004).
#[allow(clippy::too_many_arguments)]
pub fn decide_book_update(
    local_len: Option<u64>,
    local_ver: Option<i64>,
    is_tessloff_txt: bool,
    remote_len: Option<u64>,
    server_version_count: i64,
    in_tbd: bool,
    forced: bool,
    exists_on_pen: bool,
) -> Option<String> {
    if forced {
        return Some("requested".into());
    }
    if !exists_on_pen {
        return if in_tbd {
            Some("requested by pen (TBD.TXT)".into())
        } else {
            None
        };
    }
    let Some(llen) = local_len else {
        return Some(".kii missing".into());
    };
    let lv = local_ver.unwrap_or(0);
    let newer = is_tessloff_txt && server_version_count > lv;
    if remote_len.is_some() && remote_len != Some(llen) {
        Some(format!(
            "{} ({} on pen, {} on server)",
            if newer {
                format!("update v{lv} -> v{server_version_count}")
            } else {
                "file differs".into()
            },
            human(llen),
            human(remote_len.unwrap_or(0))
        ))
    } else if newer {
        Some(format!(
            "update v{lv} -> v{server_version_count} (same size)"
        ))
    } else {
        None
    }
}

pub async fn plan(pen: &Pen, api: &Client, o: &PlanOpts) -> Result<Plan> {
    let books = pen.books()?;
    let tbd = pen.tbd();
    let (versions, all) = crate::index::tessloff(api, o.refresh)
        .await
        .context("fetching version list from media server")?;

    let mut wanted: BTreeSet<String> = books.iter().map(|b| b.mid.clone()).collect();
    wanted.extend(tbd.iter().cloned());
    wanted.extend(o.force.iter().cloned());
    if let Some(only) = &o.only {
        wanted.retain(|m| only.contains(m));
    }
    let mut notes = vec![];
    let known: Vec<String> = wanted
        .iter()
        .filter(|m| versions.contains_key(*m))
        .cloned()
        .collect();
    for m in wanted.iter().filter(|m| !versions.contains_key(*m)) {
        let local = books.iter().find(|b| &b.mid == m);
        notes.push(format!(
            "{m} {}: not on the Tessloff server (try Kondoo)",
            local.map(|b| b.title()).unwrap_or("(requested by pen)")
        ));
    }
    let medias: BTreeMap<String, Media> = all
        .into_iter()
        .map(|m| (m.mid5(), m))
        .filter(|(m, _)| known.contains(m))
        .collect();

    // `.kii` sizes by URL; the URL carries the version, so a known size never changes.
    let sizes_path = cache_dir().join("kii_sizes.json");
    let mut sizes: BTreeMap<String, u64> = std::fs::read(&sizes_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let heads = futures_util::future::join_all(known.iter().filter_map(|mid| {
        let m = medias.get(mid)?;
        let v = versions[mid];
        let url = m.kii_url(v);
        let api = api.clone();
        let mid = mid.clone();
        let known_len = sizes.get(&url).copied();
        Some(async move {
            let r = match known_len {
                Some(n) => Ok(Some(n)),
                None => api.remote_len(&url).await,
            };
            (mid, url, r)
        })
    }))
    .await;
    for (_, url, r) in &heads {
        if let Ok(Some(n)) = r {
            sizes.insert(url.clone(), *n);
        }
    }
    let _ = std::fs::write(&sizes_path, serde_json::to_vec(&sizes)?);
    let remote: BTreeMap<String, Option<u64>> = heads
        .into_iter()
        .map(|(m, _, r)| (m, r.ok().flatten()))
        .collect();

    let mut jobs = vec![];
    for mid in &known {
        let Some(m) = medias.get(mid) else {
            notes.push(format!("{mid}: server has a version but no metadata"));
            continue;
        };
        let v = versions[mid];
        let rlen = remote.get(mid).copied().flatten();
        let local = books.iter().find(|b| &b.mid == mid && b.area == m.area);
        let reason = decide_book_update(
            local.and_then(|b| b.kii_len),
            local.and_then(|b| b.version()),
            local.map(|b| b.meta.contains_key("URL")).unwrap_or(false),
            rlen,
            m.version_count,
            tbd.contains(mid),
            o.force.contains(mid),
            local.is_some(),
        );
        match reason {
            Some(r) => {
                if rlen.is_none() {
                    notes.push(format!(
                        "{mid} {}: v{v} not downloadable right now (HTTP 404/timeout)",
                        m.title
                    ));
                    continue;
                }
                jobs.push(book_job(m, v, pen, r, rlen.unwrap_or(0), local));
            }
            None => {
                if let Some(b) = local {
                    let mut j = book_job(m, v, pen, String::new(), 0, None);
                    j.files.retain(|f| f.url.ends_with(".png") && !b.has_png);
                    if b.has_txt {
                        j.txt = None;
                    }
                    if !j.files.is_empty() || j.txt.is_some() {
                        j.reason = "cover/description missing".into();
                        j.tbd_mid = None;
                        jobs.push(j);
                    }
                }
            }
        }
    }

    if o.software && o.only.is_none() {
        let s = pen.settings()?;
        for (kind, key, name, ext) in [
            ("imageiso", "ImageVersion", "imageisoV", "iso"),
            ("firmware", "firmwareVersion", "firmwareV", "bin"),
        ] {
            let local = s.int(key).unwrap_or(0);
            let version = crate::netcache::daily(&format!("software_{kind}"), o.refresh, || {
                api.software_version(kind)
            })
            .await;
            match version {
                Ok(remote) if remote > local => {
                    let file = format!("{name}{remote}.{ext}");
                    let dest = pen.config_dir().join(&file);
                    if dest.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                        notes.push(format!(
                            "{file} already on pen, waiting for the pen to install it"
                        ));
                        continue;
                    }
                    let url = format!("{}/software/{file}", crate::api::FILES_BASE);
                    let size = api.remote_len(&url).await.ok().flatten().unwrap_or(0);
                    jobs.push(Job {
                        label: file.clone(),
                        reason: format!("{kind} v{local} -> v{remote}"),
                        files: vec![FileJob {
                            url,
                            dest,
                            cache_name: file.clone(),
                            expected_md5: None,
                        }],
                        txt: None,
                        tbd_mid: None,
                        size,
                        replaces: None,
                        delete_ext: Some(format!(".{ext}")),
                    });
                }
                Ok(_) => {}
                Err(e) => notes.push(format!("{kind} version check failed: {e:#}")),
            }
        }
    }
    Ok(Plan { jobs, notes })
}

pub fn newer_than(last_modified: &str, t: Option<std::time::SystemTime>) -> bool {
    let Ok(lm) = chrono::DateTime::parse_from_rfc2822(last_modified) else {
        return true;
    };
    let Some(t) = t else { return true };
    let t: chrono::DateTime<chrono::Utc> = t.into();
    lm.with_timezone(&chrono::Utc) > t
}

pub async fn full_plan(
    pen: &Pen,
    api: &Client,
    no_software: bool,
    no_kondoo: bool,
    refresh: bool,
    sink: Option<&dyn ProgressSink>,
) -> Result<FullPlan> {
    let task = sink.map(|s| {
        s.start(
            "Checking Tessloff & Kondoo updates",
            0,
            Phase::CheckingSizes,
            Some("bookii-medienservice.de / kondoo-verlag.de".into()),
        )
    });
    let popts = PlanOpts {
        software: !no_software,
        force: BTreeSet::new(),
        only: None,
        refresh,
    };
    let (tess, kitems) = tokio::join!(plan(pen, api, &popts), async {
        if no_kondoo {
            Ok(vec![])
        } else {
            kondoo::catalog(api, refresh).await
        }
    });
    let mut tess = match tess {
        Ok(p) => p,
        Err(e) => {
            if let (Some(id), Some(s)) = (task, sink) {
                s.finish(id, false, format!("{e:#}"));
            }
            return Err(e);
        }
    };
    let kitems = kitems.unwrap_or_else(|e| {
        let msg = format!("Kondoo unavailable: {e:#}");
        if let Some(s) = sink {
            s.warn(msg);
        } else {
            eprintln!("warning: {msg}");
        }
        vec![]
    });
    let books = pen.books()?;
    let tbd = pen.tbd();
    let mut kjobs = vec![];
    for it in kitems {
        let local = books.iter().find(|b| b.mid == it.mid);
        let tjob = tess.jobs.iter().position(|j| {
            j.tbd_mid.as_deref() == Some(it.mid.as_str()) && !j.reason.contains("cover")
        });
        match (local, kondoo::status(pen, &it, false, None)?) {
            (Some(_), None) => {
                if let Some(i) = tjob
                    && !tess.jobs[i].reason.starts_with("update")
                {
                    tess.jobs.remove(i);
                }
            }
            (Some(b), Some(why)) => {
                let tess_update = tjob
                    .map(|i| tess.jobs[i].reason.starts_with("update"))
                    .unwrap_or(false);
                if !tess_update && newer_than(&it.last_modified, b.kii_mtime) {
                    if let Some(i) = tjob {
                        tess.jobs.remove(i);
                    }
                    kjobs.push((it, format!("Kondoo newer: {why}")));
                }
            }
            (None, _) => {
                if tbd.contains(&it.mid) && tjob.is_none() {
                    kjobs.push((it, "requested by pen (TBD.TXT)".into()));
                }
            }
        }
    }
    let handled: BTreeSet<String> = kjobs.iter().map(|(i, _)| i.mid.clone()).collect();
    tess.notes
        .retain(|n| !handled.iter().any(|m| n.starts_with(m.as_str())));
    let fp = FullPlan {
        tess,
        kondoo: kjobs,
    };
    if let (Some(id), Some(s)) = (task, sink) {
        s.finish(
            id,
            true,
            format!("{} update(s), {}", fp.total_jobs(), human(fp.total_bytes())),
        );
    }
    Ok(fp)
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Attempts per file when the pen drops off the bus mid-write.
const PEN_WRITE_ATTEMPTS: u64 = 3;

/// Whether an error looks like the pen's USB controller hanging or resetting
/// (the kernel then fails the pending write), which is worth a retry once the
/// device answers again, unlike a full disk or a permission problem.
fn is_device_hiccup(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<std::io::Error>())
        .any(|io| {
            if io.kind() == std::io::ErrorKind::TimedOut {
                return true;
            }
            match io.raw_os_error() {
                // EIO, ENXIO, ENODEV, ETIMEDOUT
                #[cfg(unix)]
                Some(5 | 6 | 19 | 110) => true,
                // ERROR_CRC, ERROR_GEN_FAILURE, ERROR_SEM_TIMEOUT, ERROR_DEVICE_NOT_CONNECTED
                #[cfg(windows)]
                Some(23 | 31 | 121 | 1167) => true,
                _ => false,
            }
        })
}

fn is_read_only(e: &anyhow::Error) -> bool {
    cfg!(unix)
        && e.chain()
            .filter_map(|c| c.downcast_ref::<std::io::Error>())
            .any(|io| io.raw_os_error() == Some(30))
}

/// Adds a plain-language hint to pen write errors whose cause is the device.
fn explain_pen_error(e: anyhow::Error) -> anyhow::Error {
    let read_only = e
        .chain()
        .filter_map(|c| c.downcast_ref::<std::io::Error>())
        .any(|io| io.raw_os_error() == Some(30) && cfg!(unix));
    if read_only {
        e.context("the pen's filesystem went read-only after a write error; unplug and replug the pen, then retry")
    } else if is_device_hiccup(&e) {
        e.context("the pen stopped responding over USB; try another USB port or cable (no hub), then retry")
    } else {
        e
    }
}

/// Copies `src` to `dest` (see `copy_to_pen_once`). When the pen hangs or resets
/// mid-write, waits for it to come back and starts the file over, up to
/// `PEN_WRITE_ATTEMPTS` times.
pub fn copy_to_pen(
    src: &Path,
    dest: &Path,
    task_id: TaskId,
    mid: Option<&str>,
    sink: &dyn ProgressSink,
) -> Result<()> {
    let mut attempt = 1;
    let mut repaired = false;
    loop {
        match copy_to_pen_once(src, dest, task_id, mid, sink) {
            Ok(()) => return Ok(()),
            // Linux turned the pen read-only: its FAT is damaged (usually by an
            // earlier write the pen cut off). Repair it once and start over.
            Err(e) if is_read_only(&e) && !repaired && !sink.is_job_cancelled(mid) => {
                repaired = true;
                sink.set_phase(
                    task_id,
                    Phase::Retrying {
                        attempt: 1,
                        max: 1,
                        reason: "pen filesystem damaged, repairing it".into(),
                    },
                );
                crate::diag::warn(format!("pen went read-only writing {}: {e:#}", dest.display()));
                match crate::pen::Pen::repair_at(dest) {
                    Ok(_) => sink.warn("The pen's filesystem was damaged and has been repaired; writing again."),
                    Err(r) => {
                        let e = e.context(format!("repairing the pen's filesystem failed: {r}"));
                        crate::diag::error(format!("{e:#}"));
                        return Err(explain_pen_error(e));
                    }
                }
            }
            Err(e)
                if attempt < PEN_WRITE_ATTEMPTS
                    && is_device_hiccup(&e)
                    && !sink.is_job_cancelled(mid) =>
            {
                crate::diag::warn(format!(
                    "pen write of {} failed (attempt {attempt}/{PEN_WRITE_ATTEMPTS}): {e:#}; waiting to retry",
                    dest.display()
                ));
                sink.set_phase(
                    task_id,
                    Phase::Retrying {
                        attempt,
                        max: PEN_WRITE_ATTEMPTS - 1,
                        reason: format!("pen I/O error, waiting for it to recover ({e})"),
                    },
                );
                // Give the controller time to finish its reset, and wait for the
                // mount to be back if it went away.
                let dir = dest.parent().unwrap_or(dest);
                for _ in 0..30 {
                    if sink.is_job_cancelled(mid) {
                        bail!("cancelled");
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    if dir.is_dir() {
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
                attempt += 1;
            }
            Err(e) => {
                let e = explain_pen_error(e);
                crate::diag::error(format!("pen write of {} failed: {e:#}", dest.display()));
                return Err(e);
            }
        }
    }
}

/// Copies `src` to `dest` via `<dest>.part`, pacing flushes every 1 MiB, cleaning `.part` on any error,
/// and verifying SHA-256 on the written pen bytes before committing the rename.
fn copy_to_pen_once(
    src: &Path,
    dest: &Path,
    task_id: TaskId,
    mid: Option<&str>,
    sink: &dyn ProgressSink,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let part = part_path_for(dest);
    let res: Result<()> = (|| {
        let mut r = std::fs::File::open(src)?;
        let len = r.metadata()?.len();
        sink.set_len(task_id, len);
        sink.set_pos(task_id, 0);
        sink.set_phase(task_id, Phase::WritingToPen);
        let mut w =
            std::fs::File::create(&part).with_context(|| format!("creating {}", part.display()))?;
        let mut buf = vec![0u8; 512 << 10];
        let mut src_hasher = Sha256::new();
        let mut since_sync = 0u64;
        loop {
            if sink.is_job_cancelled(mid) {
                bail!("cancelled");
            }
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            src_hasher.update(&buf[..n]);
            w.write_all(&buf[..n])?;
            since_sync += n as u64;
            // Confirm every 1 MiB on the pen, so progress shows what really reached
            // its flash (writes land in RAM first) and a hanging pen shows at once.
            if since_sync >= (1 << 20) {
                w.sync_data()?;
                since_sync = 0;
            }
            sink.inc(task_id, n as u64);
        }
        sink.set_phase(task_id, Phase::FlushingFlash);
        w.sync_all()?;
        #[cfg(target_os = "linux")]
        {
            let _ = nix::fcntl::posix_fadvise(
                &w,
                0,
                0,
                nix::fcntl::PosixFadviseAdvice::POSIX_FADV_DONTNEED,
            );
        }
        drop(w);
        if sink.is_job_cancelled(mid) {
            bail!("cancelled");
        }
        let expected_sha: String = src_hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if let Some((saved_sha, saved_len)) = crate::checksum::read_sidecar(src)
            && saved_len == len
            && saved_sha != expected_sha
        {
            bail!("cache checksum mismatch before committing to pen");
        }
        sink.set_phase(task_id, Phase::Verifying);
        let pen_sha = crate::checksum::sha256_file(&part)?;
        if pen_sha != expected_sha {
            bail!("pen write verification failed (SHA-256 mismatch)");
        }
        {
            let _guard = PEN_COMMIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if sink.is_job_cancelled(mid) {
                bail!("cancelled");
            }
            std::fs::rename(&part, dest)?;
        }
        sync_parent_dir(dest);
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

pub async fn run(
    pen: &Pen,
    api: &Client,
    jobs: Vec<Job>,
    parallel: usize,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
) -> Result<usize> {
    let slots = Arc::new(tokio::sync::Semaphore::new(parallel.max(1)));
    run_with_slots(pen, api, jobs, slots, keep_cache, sink).await
}

/// Same as `run`, sharing a download semaphore across multiple active runs.
pub async fn run_with_slots(
    pen: &Pen,
    api: &Client,
    jobs: Vec<Job>,
    slots: Arc<tokio::sync::Semaphore>,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
) -> Result<usize> {
    run_with_cache(pen, api, jobs, slots, keep_cache, sink, cache_dir()).await
}

/// `run`, downloading into `cache`.
async fn run_with_cache(
    pen: &Pen,
    api: &Client,
    jobs: Vec<Job>,
    sem: Arc<tokio::sync::Semaphore>,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
    cache: PathBuf,
) -> Result<usize> {
    if jobs.is_empty() {
        return Ok(0);
    }
    let need: u64 = jobs.iter().map(|j| j.size).sum();
    if let Some((_, free)) = pen.space() {
        let freed: u64 = jobs
            .iter()
            .filter_map(|j| j.replaces.as_ref()?.metadata().ok())
            .map(|m| m.len())
            .sum();
        if need > free + freed {
            bail!(
                "not enough space on pen: need {}, free {} (+{} replaced)",
                human(need),
                human(free),
                human(freed)
            );
        }
    }
    std::fs::create_dir_all(pen.book_dir())?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Job, Vec<(PathBuf, PathBuf)>)>();

    let mut handles = vec![];
    for job in jobs {
        let api = api.clone();
        let sem = sem.clone();
        let tx = tx.clone();
        let sink = sink.clone();
        let cache = cache.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.unwrap();
            let mid = job.tbd_mid.as_deref();
            if sink.is_job_cancelled(mid) {
                return;
            }
            let mut done = vec![];
            for f in &job.files {
                if sink.is_job_cancelled(mid) {
                    return;
                }
                let name = f.dest.file_name().unwrap().to_string_lossy().to_string();
                let label = if name.ends_with(".png") {
                    format!("Downloading the cover of {}", job.title())
                } else {
                    format!("Downloading {}", job.title())
                };
                let id = sink.start(label, 0, Phase::Connecting, url_host(&f.url));
                let local = cache.join(&f.cache_name);
                let open = crate::progress::Unfinished::new(&sink, id);
                let got = api
                    .download(
                        &f.url,
                        &local,
                        id,
                        mid,
                        f.expected_md5.as_deref(),
                        sink.as_ref(),
                    )
                    .await;
                open.done();
                match got {
                    Ok(_) => {
                        sink.finish(id, true, "downloaded");
                        done.push((local, f.dest.clone()));
                    }
                    Err(e) => {
                        sink.finish(id, false, format!("{e:#}"));
                        if !sink.is_job_cancelled(mid) {
                            sink.error(format!("Failed {}: {e:#}", job.label));
                        }
                        return;
                    }
                }
            }
            if !sink.is_job_cancelled(mid) {
                let _ = tx.send((job, done));
            }
        }));
    }
    drop(tx);

    let mut ok = 0;
    while let Some((job, files)) = rx.recv().await {
        if sink.is_job_cancelled(job.tbd_mid.as_deref()) {
            for (src, _) in &files {
                let _ = std::fs::remove_file(src);
            }
            continue;
        }
        let pen_root = pen.root.clone();
        let sink_writer = sink.clone();
        let res = tokio::task::spawn_blocking({
            let job = job.clone();
            let pen_for_tbd = Pen { root: pen_root.clone() };
            let config = Pen { root: pen_root }.config_dir();
            move || {
                let _lock = crate::pen::write_lock(&pen_for_tbd.root);
                let mid = job.tbd_mid.as_deref();
                if let Some(ext) = &job.delete_ext {
                    for e in std::fs::read_dir(&config)?.flatten() {
                        if e.file_name()
                            .to_string_lossy()
                            .to_lowercase()
                            .ends_with(ext.as_str())
                        {
                            std::fs::remove_file(e.path())?;
                        }
                    }
                }
                // Checked here, under the lock: other transfers may have filled the pen since the
                // plan. The old book only goes if the new one then surely fits.
                let free = crate::pen::fs_space(&pen_for_tbd.root).map(|(_, avail)| avail).unwrap_or(u64::MAX);
                let need = job.size + (8 << 20);
                let old_len = job.replaces.as_ref().and_then(|o| o.metadata().ok()).map(|m| m.len()).unwrap_or(0);
                if free.saturating_add(old_len) < need {
                    bail!(
                        "not enough space on the pen for {}: need {}, free {}",
                        job.title(),
                        human(need),
                        human(free)
                    );
                }
                if let Some(old) = &job.replaces
                    && free < need
                    && old.exists()
                {
                    std::fs::remove_file(old)?;
                }
                for (src, dest) in &files {
                    if sink_writer.is_job_cancelled(mid) {
                        bail!("cancelled");
                    }
                    let name = dest.file_name().unwrap().to_string_lossy().to_string();
                    let label = if name.ends_with(".png") {
                        format!("Copying the cover of {} to the pen", job.title())
                    } else {
                        format!("Copying {} to the pen", job.title())
                    };
                    let id = sink_writer.start(label, 0, Phase::WritingToPen, None);
                    match copy_to_pen(src, dest, id, mid, sink_writer.as_ref()) {
                        Ok(()) => sink_writer.finish(id, true, "written"),
                        Err(e) => {
                            sink_writer.finish(id, false, format!("{e:#}"));
                            return Err(e);
                        }
                    }
                }
                if sink_writer.is_job_cancelled(mid) {
                    bail!("cancelled");
                }
                if let Some((p, body)) = &job.txt {
                    let part = part_path_for(p);
                    let mut f = std::fs::File::create(&part)?;
                    f.write_all(body.as_bytes())?;
                    f.sync_all()?;
                    drop(f);
                    std::fs::rename(&part, p)?;
                    sync_parent_dir(p);
                }
                if !keep_cache {
                    for (src, _) in &files {
                        let _ = std::fs::remove_file(src);
                        let _ = std::fs::remove_file(crate::checksum::sidecar_path(src));
                    }
                }
                // Still under the lock: TBD.TXT is a pen file too.
                Ok(job.tbd_mid.as_ref().and_then(|m| pen_for_tbd.remove_from_tbd(m).err().map(|e| (m.clone(), e))))
            }
        })
        .await;
        match res {
            Ok(Ok(tbd_err)) => {
                if let Some((m, e)) = tbd_err {
                    sink.warn(format!("Could not update TBD.TXT for {m}: {e:#}"));
                }
                sink.log(format!("Done: {} ({})", job.label, job.reason));
                ok += 1;
            }
            Ok(Err(e)) => {
                if sink.is_job_cancelled(job.tbd_mid.as_deref()) {
                    sink.warn(format!("Cancelled {} (removed/aborted)", job.label));
                } else {
                    sink.error(format!("Failed {}: {e:#}", job.label));
                }
            }
            Err(e) => {
                sink.error(format!("Writer task panicked for {}: {e:#}", job.label));
            }
        }
    }
    if sink.is_cancelled() {
        for h in &handles {
            h.abort();
        }
    }
    for h in handles {
        let _ = h.await;
    }
    Ok(ok)
}

/// Kondoo books as a pipeline: up to `parallel` download and unpack at once while one writer
/// puts the finished ones on the pen (alongside a Tessloff run, through the same pen lock).
pub async fn run_kondoo(
    pen: &Pen,
    api: &Client,
    items: Vec<(kondoo::Item, String)>,
    parallel: usize,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
) -> usize {
    let slots = Arc::new(tokio::sync::Semaphore::new(parallel.max(1)));
    run_kondoo_with_slots(pen, api, items, slots, keep_cache, sink).await
}

/// Same as `run_kondoo`, sharing a download semaphore across multiple active runs.
pub async fn run_kondoo_with_slots(
    pen: &Pen,
    api: &Client,
    items: Vec<(kondoo::Item, String)>,
    slots: Arc<tokio::sync::Semaphore>,
    keep_cache: bool,
    sink: Arc<dyn ProgressSink>,
) -> usize {
    let cache = cache_dir();
    let fetch = {
        let (api, sink) = (api.clone(), sink.clone());
        move |(it, why): (kondoo::Item, String)| {
            let (api, sink, cache) = (api.clone(), sink.clone(), cache.clone());
            async move {
                if sink.is_job_cancelled(Some(&it.mid)) {
                    bail!("cancelled");
                }
                Ok((kondoo::prepare(&api, &it, sink, &cache).await?, it, why))
            }
        }
    };
    let write = {
        let (pen, sink) = (pen.clone(), sink.clone());
        move |(ready, it, why): (kondoo::Prepared, kondoo::Item, String)| {
            if sink.is_job_cancelled(Some(&it.mid)) {
                bail!("cancelled");
            }
            kondoo::write_prepared(&pen, ready, keep_cache, sink.as_ref())?;
            sink.log(format!("Done: {} {} ({why})", it.mid, it.title));
            Ok(())
        }
    };
    let titles: BTreeMap<String, String> = items.iter().map(|(it, _)| (it.mid.clone(), it.title.clone())).collect();
    let s = sink.clone();
    let out = crate::pipeline::run_with_slots(items, None, slots, |(it, _)| it.mid.clone(), move || s.is_cancelled(), fetch, write).await;
    for (mid, e) in &out.failed {
        let title = titles.get(mid).map(String::as_str).unwrap_or("");
        if sink.is_job_cancelled(Some(mid)) {
            sink.warn(format!("Cancelled {mid} {title}"));
        } else {
            sink.error(format!("Failed {mid} {title}: {e}"));
        }
    }
    out.done.len()
}

pub fn print_plan(p: &Plan) {
    for n in &p.notes {
        println!("  note: {n}");
    }
    if p.jobs.is_empty() {
        println!("Everything is up to date.");
        return;
    }
    let total: u64 = p.jobs.iter().map(|j| j.size).sum();
    println!("{} transfer(s), {}:", p.jobs.len(), human(total));
    for j in &p.jobs {
        println!(
            "  {:<45} {:>10}  {}",
            j.label,
            if j.size > 0 {
                human(j.size)
            } else {
                "-".into()
            },
            j.reason
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::{NullSink, ProgressEvent};
    use crate::testserver::Server;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Cancels everything after `after` progress events, or one MID from the start.
    struct Cancel {
        events: AtomicUsize,
        after: usize,
        mid: Option<&'static str>,
    }

    impl ProgressSink for Cancel {
        fn emit(&self, _event: ProgressEvent) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn is_cancelled(&self) -> bool {
            self.events.load(Ordering::Relaxed) >= self.after
        }
        fn is_mid_cancelled(&self, mid: &str) -> bool {
            self.mid == Some(mid)
        }
    }

    fn bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
    }

    fn client() -> Client {
        Client {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            segments: 2,
        }
    }

    fn fake_pen(tbd: &str) -> (tempfile::TempDir, Pen) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("configure")).unwrap();
        std::fs::create_dir_all(dir.path().join("book")).unwrap();
        std::fs::write(dir.path().join("configure/settings.ini"), "firmwareVersion=1\r\n").unwrap();
        std::fs::write(dir.path().join("configure/TBD.TXT"), tbd).unwrap();
        let pen = Pen::open(dir.path().to_path_buf()).unwrap();
        (dir, pen)
    }

    /// The pen's book folder, without the books' own files.
    fn stray_files(pen: &Pen) -> Vec<String> {
        std::fs::read_dir(pen.book_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part"))
            .collect()
    }

    /// A Tessloff-style job for book 09540: .kii and cover from `s`, then its .txt.
    fn book_job(s: &Server, pen: &Pen, kii: &[u8], png: &[u8], replaces: bool) -> Job {
        s.put("/09540.kii", kii);
        s.put("/09540.png", png);
        let book = pen.book_dir();
        Job {
            label: "09540 Drachen".into(),
            reason: "requested by pen".into(),
            files: vec![
                FileJob {
                    url: s.url("/09540.kii"),
                    dest: book.join("09540_de.kii"),
                    cache_name: "09540_v3.kii".into(),
                    expected_md5: Some(crate::checksum::md5_hex(kii)),
                },
                FileJob {
                    url: s.url("/09540.png"),
                    dest: book.join("09540_de.png"),
                    cache_name: "09540_v3.png".into(),
                    expected_md5: None,
                },
            ],
            txt: Some((book.join("09540_de.txt"), "Name: Drachen\r\nBook Version: 3\r\n".into())),
            tbd_mid: Some("09540".into()),
            size: (kii.len() + png.len()) as u64,
            replaces: replaces.then(|| book.join("09540_de.kii")),
            delete_ext: None,
        }
    }

    async fn run_jobs(pen: &Pen, jobs: Vec<Job>, sink: Arc<dyn ProgressSink>, cache: &Path) -> usize {
        let sem = Arc::new(tokio::sync::Semaphore::new(2));
        run_with_cache(pen, &client(), jobs, sem, false, sink, cache.to_path_buf())
            .await
            .unwrap()
    }

    #[test]
    fn copy_to_pen_replaces_a_leftover_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cache.kii");
        let dest = dir.path().join("09540_de.kii");
        let body = bytes(3 << 20, 1);
        std::fs::write(&src, &body).unwrap();
        // A copy that was cut off earlier (pen unplugged, Otter closed).
        std::fs::write(part_path_for(&dest), b"half a book").unwrap();
        copy_to_pen(&src, &dest, 1, None, &NullSink).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!part_path_for(&dest).exists());
    }

    #[test]
    fn cancelled_copy_keeps_the_old_book() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cache.kii");
        let dest = dir.path().join("09540_de.kii");
        std::fs::write(&src, bytes(4 << 20, 2)).unwrap();
        std::fs::write(&dest, b"old version").unwrap();
        let sink = Cancel { events: AtomicUsize::new(0), after: 6, mid: None };
        assert!(copy_to_pen(&src, &dest, 1, None, &sink).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old version");
        assert!(!part_path_for(&dest).exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_copy_keeps_the_old_book() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("book");
        std::fs::create_dir_all(&book).unwrap();
        let src = dir.path().join("cache.kii");
        let dest = book.join("09540_de.kii");
        std::fs::write(&src, bytes(100_000, 3)).unwrap();
        std::fs::write(&dest, b"old version").unwrap();
        std::fs::set_permissions(&book, std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = copy_to_pen(&src, &dest, 1, None, &NullSink);
        std::fs::set_permissions(&book, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old version");
    }

    #[tokio::test]
    async fn gets_a_requested_book_over_a_flaky_line() {
        let s = Server::start();
        let (_d, pen) = fake_pen("MID=9540\r\nMID=123\r\n");
        let cache = tempfile::tempdir().unwrap();
        let kii = bytes(2 << 20, 4);
        let png = bytes(20_000, 5);
        let job = book_job(&s, &pen, &kii, &png, false);
        s.cut("/09540.kii", 2, 300_000);
        s.cut("/09540.png", 1, 1_000);

        assert_eq!(run_jobs(&pen, vec![job], Arc::new(NullSink), cache.path()).await, 1);
        let book = pen.book_dir();
        assert_eq!(std::fs::read(book.join("09540_de.kii")).unwrap(), kii);
        assert_eq!(std::fs::read(book.join("09540_de.png")).unwrap(), png);
        assert!(std::fs::read_to_string(book.join("09540_de.txt")).unwrap().contains("Drachen"));
        assert_eq!(pen.tbd(), ["00123"]);
        assert!(stray_files(&pen).is_empty());
        assert_eq!(pen.books().unwrap().len(), 1);
        // Without keep_cache the downloads are gone afterwards.
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_failed_download_leaves_the_pen_as_it_was() {
        let s = Server::start();
        let (_d, pen) = fake_pen("MID=9540\r\n");
        let cache = tempfile::tempdir().unwrap();
        let mut job = book_job(&s, &pen, &bytes(500_000, 6), &bytes(1_000, 7), false);
        // The cover is missing on the server: nothing of the book may land on the pen.
        job.files[1].url = s.url("/missing.png");

        assert_eq!(run_jobs(&pen, vec![job], Arc::new(NullSink), cache.path()).await, 0);
        assert_eq!(std::fs::read_dir(pen.book_dir()).unwrap().count(), 0);
        assert_eq!(pen.tbd(), ["09540"]);
    }

    #[tokio::test]
    async fn a_cancelled_book_leaves_the_pen_as_it_was() {
        let s = Server::start();
        let (_d, pen) = fake_pen("MID=9540\r\n");
        let cache = tempfile::tempdir().unwrap();
        let job = book_job(&s, &pen, &bytes(500_000, 8), &bytes(1_000, 9), false);
        let sink = Arc::new(Cancel { events: AtomicUsize::new(0), after: usize::MAX, mid: Some("09540") });

        assert_eq!(run_jobs(&pen, vec![job], sink, cache.path()).await, 0);
        assert_eq!(std::fs::read_dir(pen.book_dir()).unwrap().count(), 0);
        assert_eq!(pen.tbd(), ["09540"]);
    }

    #[tokio::test]
    async fn updates_a_book_only_once_the_new_one_is_complete() {
        let s = Server::start();
        let (_d, pen) = fake_pen("");
        let cache = tempfile::tempdir().unwrap();
        let book = pen.book_dir();
        std::fs::write(book.join("09540_de.kii"), b"version 2").unwrap();
        std::fs::write(book.join("09540_de.png"), b"old cover").unwrap();
        std::fs::write(book.join("09540_de.txt"), "Name: Drachen\r\nBook Version: 2\r\n").unwrap();

        // The update breaks off for good: version 2 stays playable.
        let new = bytes(1 << 20, 10);
        let job = book_job(&s, &pen, &new, &bytes(5_000, 11), true);
        s.cut("/09540.kii", 100, 10_000);
        assert_eq!(run_jobs(&pen, vec![job.clone()], Arc::new(NullSink), cache.path()).await, 0);
        assert_eq!(std::fs::read(book.join("09540_de.kii")).unwrap(), b"version 2");
        assert!(std::fs::read_to_string(book.join("09540_de.txt")).unwrap().contains("Version: 2"));
        assert!(stray_files(&pen).is_empty());

        // Next try succeeds and picks up the partial download.
        s.cut("/09540.kii", 0, 0);
        assert_eq!(run_jobs(&pen, vec![job], Arc::new(NullSink), cache.path()).await, 1);
        assert_eq!(std::fs::read(book.join("09540_de.kii")).unwrap(), new);
        assert!(std::fs::read_to_string(book.join("09540_de.txt")).unwrap().contains("Version: 3"));
        assert_eq!(pen.books().unwrap().len(), 1);
    }

    #[test]
    fn update_rule_respects_size_and_source() {
        // Kondoo txt (no URL line), identical size, different version number -> no update.
        assert_eq!(
            decide_book_update(
                Some(332_923_173),
                Some(2),
                false,
                Some(332_923_173),
                3,
                false,
                false,
                true
            ),
            None
        );
        // Same size, Tessloff txt (has URL line), newer versionCount -> update.
        let r = decide_book_update(
            Some(3_000_000),
            Some(2),
            true,
            Some(3_000_000),
            3,
            false,
            false,
            true,
        );
        assert!(r.unwrap().contains("update v2 -> v3"));
        // Size differs (09690 case: same txt version, larger server file) -> update.
        let r = decide_book_update(
            Some(3_000_000),
            Some(2),
            true,
            Some(3_600_000),
            2,
            false,
            false,
            true,
        );
        assert!(r.unwrap().contains("file differs"));
        // Requested in TBD.TXT and not on pen -> download.
        let r = decide_book_update(None, None, false, Some(594_000_000), 10, true, false, false);
        assert!(r.unwrap().contains("TBD.TXT"));
    }
}
