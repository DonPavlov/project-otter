//! GUI for tiptoi pens: pen picker, My pen, tiptoi catalog, Device & Backups.
//! All network and USB I/O runs off-thread and reports through `ProgressEvent` + `Msg`.

use crate::lang::{t, tf};
use super::covers::{self, Covers};
use super::theme::{Palette, card_frame, pill, primary_button};
use crate::pen::human;
use crate::progress::{ChannelSink, Phase, ProgressEvent, ProgressSink, TaskId};
use crate::tiptoi::{
    self, BackupSummary, Catalog, FirmwareStatus, Installed, KnownPen, PenKind,
    Product, TiptoiPen,
};
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipTab {
    MyPen,
    Catalog,
    Backups,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    NotOnPen,
    OnPen,
    Updates,
}

enum Job {
    Install(Vec<Product>),
    /// Same as Install, for titles already on the pen.
    Update(Vec<Product>),
    Import(Vec<PathBuf>),
    Delete(String),
    CleanJunk,
    Backup(PathBuf),
    Restore(PathBuf),
    StageFirmware(tiptoi::Firmware),
    Eject,
    /// Read every title and report the damaged ones.
    Check,
}

enum Msg {
    Pens(Vec<TiptoiPen>),
    Titles(PathBuf, Vec<Installed>, Vec<(PathBuf, u64)>),
    Catalog(Result<Catalog, String>),
    Articles(tiptoi::Articles),
    Progress(ProgressEvent),
    Done(Result<String, String>),
    /// Damaged titles of the pen at this root, after a check.
    Damaged(PathBuf, Vec<(String, tiptoi::Damage)>),
}

struct ActiveJob {
    label: String,
    phase: Phase,
    /// Sums over every step of the job (downloads and pen writes run side by side).
    pos: u64,
    total: u64,
    host: Option<String>,
    started: Instant,
    samples: VecDeque<(Instant, u64)>,
    cancel: Arc<AtomicBool>,
    steps: BTreeMap<TaskId, Step>,
}

struct Step {
    label: String,
    phase: Phase,
    pos: u64,
    total: u64,
    done: bool,
}

impl ActiveJob {
    /// Totals and the phase to show, from the steps; the pen step wins, it is the slow one.
    fn refresh(&mut self, now: Instant) {
        self.pos = self.steps.values().map(|s| s.pos).sum();
        self.total = self.steps.values().map(|s| s.total.max(s.pos)).sum();
        let active = || self.steps.values().filter(|s| !s.done && s.label != self.label);
        let pen = active().find(|s| matches!(s.phase, Phase::WritingToPen | Phase::FlushingFlash | Phase::ReadingPen));
        // Jobs without sub-steps (backup, check, restore) report on their own step.
        let own = self.steps.values().find(|s| !s.done && s.label == self.label);
        if let Some(s) = pen.or_else(|| active().next()).or(own) {
            self.phase = s.phase.clone();
        }
        self.samples.push_back((now, self.pos));
        while self.samples.front().is_some_and(|(ts, _)| now.duration_since(*ts) > Duration::from_secs(3)) {
            self.samples.pop_front();
        }
    }

    /// Labels of the steps running now.
    fn running(&self) -> Vec<&str> {
        self.steps.values().filter(|s| !s.done && s.label != self.label).map(|s| s.label.as_str()).collect()
    }
}

impl ActiveJob {
    fn speed_bps(&self) -> f64 {
        if self.samples.len() < 2 {
            return 0.0;
        }
        let (t0, b0) = self.samples.front().copied().unwrap();
        let (_, b1) = self.samples.back().copied().unwrap();
        let dt = Instant::now().duration_since(t0).as_secs_f64();
        if dt <= 0.05 || b1 < b0 {
            0.0
        } else {
            (b1 - b0) as f64 / dt
        }
    }

    fn stalled_for(&self) -> Option<Duration> {
        if !matches!(
            self.phase,
            Phase::Downloading { .. } | Phase::WritingToPen | Phase::FlushingFlash
        ) {
            return None;
        }
        let last = self.samples.back().map(|(t, _)| *t).unwrap_or(self.started);
        Some(last.elapsed()).filter(|d| *d >= Duration::from_secs(3))
    }

    fn eta_secs(&self) -> Option<u64> {
        if self.stalled_for().is_some() {
            return None;
        }
        let speed = self.speed_bps();
        if speed < 1.0 || self.total == 0 || self.pos >= self.total {
            return None;
        }
        Some(((self.total - self.pos) as f64 / speed) as u64)
    }
}

pub struct TiptoiUi {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    wake: Arc<dyn Fn() + Send + Sync>,
    pub tab: TipTab,
    pub pens: Vec<TiptoiPen>,
    pub selected: Option<String>,
    /// Started with `--pen <folder>`: only this pen is used.
    pinned: Option<PathBuf>,
    titles: Vec<Installed>,
    junk: Vec<(PathBuf, u64)>,
    titles_for: Option<PathBuf>,
    catalog: Option<Catalog>,
    articles: Option<tiptoi::Articles>,
    pub grid_view: bool,
    /// Until when the "Update all" button blinks (after a click on the updates badge).
    flash_update: Option<Instant>,
    catalog_error: Option<String>,
    catalog_loading: bool,
    polling: bool,
    /// The first pen poll has answered.
    pub polled: bool,
    last_poll: Option<Instant>,
    job: Option<ActiveJob>,
    /// Titles clicked while an install runs join it here.
    feed: Option<tokio::sync::mpsc::UnboundedSender<Product>>,
    /// Actions clicked while a job runs; they start one after another.
    queued: VecDeque<(PathBuf, String, Job)>,
    /// Pen the running job (and its feed) belongs to.
    job_root: Option<PathBuf>,
    /// Titles requested and not finished yet (no second click on them).
    pending: HashSet<(PathBuf, String)>,
    parallel: usize,
    pub banner: Option<(bool, String, Instant)>,
    pen_query: String,
    query: String,
    filter: Filter,
    category: String,
    confirm_delete: Option<String>,
    /// Damaged titles found by the last check, for the pen at `damaged_for`.
    damaged: Vec<(String, tiptoi::Damage)>,
    damaged_for: Option<PathBuf>,
    pub backup_dir: PathBuf,
    backups_cache: Vec<BackupSummary>,
    known_cache: Vec<KnownPen>,
    seen_recorded: HashSet<PathBuf>,
}

fn pen_key(p: &TiptoiPen) -> String {
    p.key()
}

impl TiptoiUi {
    pub fn new(
        wake: Arc<dyn Fn() + Send + Sync>,
        selected: Option<String>,
        backup_dir: Option<PathBuf>,
        parallel: usize,
    ) -> Self {
        let (tx, rx) = channel();
        let dir = backup_dir.unwrap_or_else(tiptoi::default_backup_root);
        let backups_cache = tiptoi::list_all_backups(&dir);
        let known_cache = tiptoi::load_known_pens();
        let mut s = Self {
            tx,
            rx,
            wake,
            tab: TipTab::MyPen,
            pens: Vec::new(),
            selected,
            pinned: None,
            titles: Vec::new(),
            junk: Vec::new(),
            titles_for: None,
            catalog: None,
            articles: None,
            grid_view: true,
            flash_update: None,
            catalog_error: None,
            catalog_loading: false,
            polling: false,
            polled: false,
            last_poll: None,
            job: None,
            feed: None,
            queued: VecDeque::new(),
            job_root: None,
            pending: HashSet::new(),
            parallel: parallel.max(1),
            banner: None,
            pen_query: String::new(),
            query: String::new(),
            filter: Filter::All,
            category: "All".into(),
            confirm_delete: None,
            damaged: Vec::new(),
            damaged_for: None,
            backup_dir: dir,
            backups_cache,
            known_cache,
            seen_recorded: HashSet::new(),
        };
        s.load_catalog(false);
        s
    }

    pub fn pen(&self) -> Option<&TiptoiPen> {
        let sel = self.selected.as_deref();
        self.pens
            .iter()
            .find(|p| Some(pen_key(p).as_str()) == sel || sel.is_some_and(|w| p.root.as_path() == std::path::Path::new(w)))
            .or_else(|| self.pens.first())
    }

    pub fn select_key(&mut self, key: String) {
        if self.selected.as_deref() != Some(key.as_str()) {
            self.selected = Some(key);
            self.titles.clear();
            self.junk.clear();
            self.titles_for = None;
            self.confirm_delete = None;
            self.reload_titles();
        }
    }

    pub fn has_active_job(&self) -> bool {
        self.job.is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_polling(&self) -> bool {
        self.polling
    }

    /// Stops the running job; what was waiting goes too.
    pub fn cancel_active(&mut self) {
        if let Some(j) = &self.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
        self.queued.clear();
        self.pending.clear();
        self.feed = None;
    }

    /// Titles in work on the pen shown now.
    fn pending_here(&self) -> HashSet<String> {
        let root = self.pen().map(|p| p.root.clone());
        self.pending.iter().filter(|(r, _)| Some(r) == root.as_ref()).map(|(_, n)| n.clone()).collect()
    }

    /// After a repair or delete, reads only the titles still marked damaged again.
    fn recheck_damaged(&mut self) {
        let Some(root) = self.damaged_for.clone().filter(|_| !self.damaged.is_empty()) else { return };
        let files: Vec<String> = self.damaged.iter().map(|(f, _)| f.clone()).collect();
        self.spawn(move |tx| {
            let still = files
                .into_iter()
                .filter(|f| root.join(f).is_file())
                .filter_map(|f| tiptoi::check_gme(&root.join(&f), |_| true).map(|d| (f, d)))
                .collect();
            let _ = tx.send(Msg::Damaged(root, still));
        });
    }

    fn damage_of(&self, file: &str) -> Option<&tiptoi::Damage> {
        let here = self.damaged_for.as_ref().zip(self.pen()).is_some_and(|(d, p)| *d == p.root);
        self.damaged.iter().find(|(f, _)| here && f == file).map(|(_, d)| d)
    }

    pub fn import_files(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if self.pen().is_none() {
            self.banner = Some((false, t("Connect a tiptoi pen before dropping .gme files.", "Zuerst einen tiptoi-Stift anschließen, dann .gme-Dateien hineinziehen.").into(), Instant::now()));
            return;
        }
        self.start(&tf!("Importing {} .gme file(s)", "Importiere {} .gme-Datei(en)", files.len()), Job::Import(files));
    }

    fn spawn<F: FnOnce(Sender<Msg>) + Send + 'static>(&self, f: F) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            f(tx);
            wake();
        });
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
    }

    pub fn load_catalog(&mut self, refresh: bool) {
        self.catalog_loading = true;
        self.spawn(move |tx| {
            let (cat_res, articles) = Self::rt().block_on(async {
                let c = match crate::api::Client::new(1) {
                    Ok(c) => c.http,
                    Err(e) => return (Err(format!("{e:#}")), None),
                };
                let cat = tiptoi::load_catalog(&c, refresh).await.map_err(|e| format!("{e:#}"));
                // Only for covers; the catalog works without it.
                let art = tiptoi::load_articles(&c, refresh).await.ok();
                (cat, art)
            });
            let _ = tx.send(Msg::Catalog(cat_res));
            if let Some(a) = articles {
                let _ = tx.send(Msg::Articles(a));
            }
        });
    }

    /// Category names follow the UI language, so a language switch starts from "All" again.
    pub fn reset_filters(&mut self) {
        self.category = "All".into();
    }

    pub fn pin(&mut self, root: PathBuf) {
        self.selected = Some(root.display().to_string());
        self.pinned = Some(root);
    }

    pub fn poll_pens(&mut self) {
        if self.polling || self.job.is_some() {
            return;
        }
        self.polling = true;
        self.last_poll = Some(Instant::now());
        let pinned = self.pinned.clone();
        self.spawn(move |tx| {
            let pens = match &pinned {
                Some(root) => TiptoiPen::open(root.clone()).into_iter().collect(),
                None => TiptoiPen::detect_all(),
            };
            let _ = tx.send(Msg::Pens(pens));
        });
    }

    fn reload_titles(&mut self) {
        let Some(pen) = self.pen().cloned() else { return };
        self.spawn(move |tx| {
            let t = pen.installed();
            let j = pen.junk_files();
            let _ = tx.send(Msg::Titles(pen.root.clone(), t, j));
        });
    }

    fn start(&mut self, label: &str, job: Job) {
        let Some(root) = self.pen().map(|p| p.root.clone()) else { return };
        self.start_on(root, label, job);
    }

    /// Runs `job` on the pen at `root`, the pen it was clicked on, even when another one is shown.
    fn start_on(&mut self, root: PathBuf, label: &str, job: Job) {
        if let Job::Install(list) | Job::Update(list) = &job {
            self.pending.extend(list.iter().map(|p| (root.clone(), p.name.clone())));
        }
        if self.job.is_some() {
            // Titles join the install running on the same pen; anything else waits its turn.
            if let (Job::Install(list) | Job::Update(list), Some(feed)) = (&job, &self.feed)
                && self.job_root.as_ref() == Some(&root)
                && list.iter().all(|p| feed.send(p.clone()).is_ok())
            {
                return;
            }
            self.queued.push_back((root, label.to_string(), job));
            return;
        }
        let Some(pen) = self.pens.iter().find(|p| p.root == root).cloned() else {
            self.pending.retain(|(r, _)| *r != root);
            self.banner = Some((false, tf!("{label}: the pen is no longer connected", "{label}: Der Stift ist nicht mehr angeschlossen"), Instant::now()));
            return;
        };
        self.job_root = Some(root);
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(ActiveJob {
            label: label.into(),
            phase: Phase::Connecting,
            pos: 0,
            total: 0,
            host: None,
            started: Instant::now(),
            samples: VecDeque::from([(Instant::now(), 0)]),
            cancel: cancel.clone(),
            steps: BTreeMap::new(),
        });
        let more = if matches!(job, Job::Install(_) | Job::Update(_)) {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            self.feed = Some(tx);
            Some(rx)
        } else {
            None
        };
        let parallel = self.parallel;
        let wake = self.wake.clone();
        let label = label.to_string();
        let cat = self.catalog.clone().unwrap_or_default();
        self.spawn(move |tx| {
            let (ptx, prx) = channel::<ProgressEvent>();
            let tx_fwd = tx.clone();
            let wake_fwd = wake.clone();
            let fwd = std::thread::spawn(move || {
                while let Ok(ev) = prx.recv() {
                    let _ = tx_fwd.send(Msg::Progress(ev));
                    wake_fwd();
                }
            });
            let sink: Arc<dyn ProgressSink> = Arc::new(ChannelSink::new(
                ptx,
                cancel,
                Arc::new(std::sync::Mutex::new(HashSet::new())),
                None,
            ));
            let tid = sink.start(label.clone(), 0, Phase::Connecting, None);
            let updating = matches!(job, Job::Update(_));
            let res: anyhow::Result<String> = (|| match job {
                Job::Install(list) | Job::Update(list) => Self::rt().block_on(async {
                    let c = crate::api::Client::new(1)?.http;
                    let out = tiptoi::install_many(&c, &pen, &cat, list, more, parallel, sink.clone()).await;
                    let shown = |k: &str| k.trim_end_matches(".gme").replace('_', " ");
                    let ok = match (out.done.len(), updating) {
                        (0, _) => String::new(),
                        (1, true) => tf!("{} updated", "{} aktualisiert", shown(&out.done[0])),
                        (1, false) => tf!("{} installed", "{} installiert", shown(&out.done[0])),
                        (n, true) => tf!("{n} titles updated", "{n} Titel aktualisiert"),
                        (n, false) => tf!("{n} titles installed", "{n} Titel installiert"),
                    };
                    if sink.is_cancelled() {
                        anyhow::bail!("{}", t("cancelled", "abgebrochen"));
                    }
                    if out.failed.is_empty() {
                        return Ok(ok);
                    }
                    let failed: Vec<String> = out.failed.iter().map(|(k, e)| format!("{}: {e}", shown(k))).collect();
                    let failed = tf!("failed: {}", "fehlgeschlagen: {}", failed.join("; "));
                    anyhow::bail!("{}", if ok.is_empty() { failed } else { format!("{ok}, {failed}") })
                }),
                Job::Import(files) => {
                    let mut n = 0usize;
                    for src in files {
                        let name = src
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("title.gme")
                            .to_string();
                        let t = sink.start(tf!("Importing {name}", "Importiere {name}"), 0, Phase::WritingToPen, None);
                        pen.import_local_gme(&src, sink.as_ref(), t)?;
                        sink.finish(t, true, format!("{name} imported"));
                        n += 1;
                    }
                    Ok(format!("{n} title(s) imported"))
                }
                Job::Delete(f) => {
                    pen.delete(&f)?;
                    Ok(tf!("Deleted {f}", "{f} gelöscht"))
                }
                Job::CleanJunk => {
                    let (count, freed) = pen.clean_junk()?;
                    Ok(tf!("Removed {count} junk item(s), freed {}", "{count} Reste entfernt, {} frei geworden", human(freed)))
                }
                Job::Backup(dir) => {
                    let d = tiptoi::backup_with_progress(&pen, &dir, sink.as_ref(), tid)?;
                    Ok(tf!("Backup saved to {}", "Sicherung gespeichert unter {}", d.display()))
                }
                Job::Restore(dir) => {
                    let n = tiptoi::restore_with_progress(&pen, &dir, false, sink.as_ref(), tid)?;
                    Ok(format!("{} missing title(s) restored", n.len()))
                }
                Job::StageFirmware(fw) => Self::rt().block_on(async {
                    let c = crate::api::Client::new(1)?.http;
                    let file = pen.stage_firmware(&c, &fw, sink.as_ref(), tid).await?;
                    Ok(tf!("Staged {file} on pen; disconnect and power on pen to apply", "{file} liegt auf dem Stift; Stift abziehen und einschalten, um es aufzuspielen"))
                }),
                Job::Eject => {
                    pen.eject()?;
                    Ok("Pen ejected, safe to unplug".into())
                }
                Job::Check => {
                    let found = pen.check_titles(sink.as_ref(), tid)?;
                    let n = found.len();
                    let _ = tx.send(Msg::Damaged(pen.root.clone(), found));
                    Ok(match n {
                        0 => tf!("All {} titles are fine", "Alle {} Titel sind in Ordnung", pen.installed().len()),
                        1 => t("1 damaged title found", "1 beschädigter Titel gefunden").into(),
                        n => tf!("{n} damaged titles found", "{n} beschädigte Titel gefunden"),
                    })
                }
            })();
            match &res {
                Ok(m) => sink.finish(tid, true, m.clone()),
                Err(e) => sink.finish(tid, false, format!("{e:#}")),
            }
            drop(sink);
            let _ = fwd.join();
            let _ = tx.send(Msg::Done(res.map_err(|e| format!("{e:#}"))));
        });
    }

    fn drain(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Pens(p) => {
                    self.polling = false;
                    self.polled = true;
                    for pen in &p {
                        if self.seen_recorded.insert(pen.root.clone()) {
                            tiptoi::record_tiptoi_seen(pen, None);
                            self.known_cache = tiptoi::load_known_pens();
                        }
                    }
                    self.pens = p;
                    let root = self.pen().map(|x| x.root.clone());
                    if root != self.titles_for {
                        self.titles.clear();
                        self.junk.clear();
                        self.titles_for = None;
                        if root.is_some() {
                            self.reload_titles();
                        }
                    }
                }
                Msg::Titles(root, t, j) => {
                    if self.pen().map(|p| &p.root) == Some(&root) {
                        self.titles = t;
                        self.junk = j;
                        self.titles_for = Some(root);
                    }
                }
                Msg::Articles(a) => self.articles = Some(a),
                Msg::Catalog(r) => {
                    self.catalog_loading = false;
                    match r {
                        Ok(c) => {
                            self.catalog = Some(c);
                            self.catalog_error = None;
                        }
                        Err(e) => self.catalog_error = Some(e),
                    }
                }
                Msg::Progress(ev) => {
                    let now = Instant::now();
                    if let Some(j) = &mut self.job {
                        match ev {
                            ProgressEvent::Start { id, label, total, phase, host } => {
                                if host.is_some() {
                                    j.host = host;
                                }
                                j.steps.insert(id, Step { label, phase, pos: 0, total, done: false });
                            }
                            ProgressEvent::Phase { id, phase } => {
                                if let Some(s) = j.steps.get_mut(&id) {
                                    s.phase = phase;
                                }
                            }
                            ProgressEvent::Length { id, total } => {
                                if let Some(s) = j.steps.get_mut(&id) {
                                    s.total = total;
                                }
                            }
                            ProgressEvent::Advance { id, delta } => {
                                if let Some(s) = j.steps.get_mut(&id) {
                                    s.pos = s.pos.saturating_add(delta);
                                }
                            }
                            ProgressEvent::Position { id, pos } => {
                                if let Some(s) = j.steps.get_mut(&id) {
                                    s.pos = pos;
                                }
                            }
                            ProgressEvent::Finish { id, .. } => {
                                if let Some(s) = j.steps.get_mut(&id) {
                                    s.done = true;
                                    s.total = s.total.max(s.pos);
                                    s.pos = s.total;
                                }
                            }
                            ProgressEvent::Log { .. } => {}
                        }
                        j.refresh(now);
                    }
                }
                Msg::Damaged(root, list) => {
                    self.damaged = list;
                    self.damaged_for = Some(root);
                }
                Msg::Done(r) => {
                    self.job = None;
                    self.feed = None;
                    self.job_root = None;
                    self.pending.clear();
                    for (root, _, job) in &self.queued {
                        if let Job::Install(list) | Job::Update(list) = job {
                            self.pending.extend(list.iter().map(|p| (root.clone(), p.name.clone())));
                        }
                    }
                    self.recheck_damaged();
                    self.banner = Some(match r {
                        Ok(m) => (true, m, Instant::now()),
                        Err(e) => (false, e, Instant::now()),
                    });
                    self.backups_cache = tiptoi::list_all_backups(&self.backup_dir);
                    self.known_cache = tiptoi::load_known_pens();
                    // Read the titles again but keep showing the old list until they arrive.
                    self.reload_titles();
                    self.poll_pens();
                    if let Some((root, label, job)) = self.queued.pop_front() {
                        self.start_on(root, &label, job);
                    }
                }
            }
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context, poll_now: bool) {
        self.drain();
        if poll_now || self.last_poll.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.poll_pens();
        }
        ctx.request_repaint_after(Duration::from_millis(if self.job.is_some() { 150 } else { 1000 }));
    }

    fn outdated(&self) -> Vec<Product> {
        let Some(cat) = &self.catalog else {
            return Vec::new();
        };
        let mut v: Vec<Product> = self
            .titles
            .iter()
            .filter(|i| i.outdated(cat))
            .filter_map(|i| cat.match_installed(i).cloned())
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v.dedup_by(|a, b| a.name == b.name);
        v
    }

    // ------------------------------------------------------------ sidebar

    pub fn sidebar(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let upd = self.outdated().len();
        let fw_upd = self
            .pen()
            .is_some_and(|pen| {
                matches!(
                    pen.firmware_status(self.catalog.as_ref().and_then(|c| c.firmware.as_ref())),
                    FirmwareStatus::UpdateAvailable { .. }
                )
            });
        let badges = [
            (
                TipTab::MyPen,
                t("My pen", "Mein Stift"),
                (!self.titles.is_empty()).then(|| self.titles.len().to_string()),
                upd > 0,
            ),
            (
                TipTab::Catalog,
                t("tiptoi catalog", "tiptoi-Katalog"),
                self.catalog.as_ref().map(|c| c.products.len().to_string()),
                false,
            ),
            (
                TipTab::Backups,
                t("Device & Backups", "Gerät & Sicherungen"),
                fw_upd.then(|| "FW".into()),
                fw_upd,
            ),
        ];
        for (tab, label, badge, warn_hl) in badges {
            let selected = self.tab == tab;
            let resp = egui::Frame::NONE
                .fill(if selected { p.accent_soft } else { egui::Color32::TRANSPARENT })
                .stroke(if selected {
                    egui::Stroke::new(1.0_f32, p.accent.linear_multiply(0.5))
                } else {
                    egui::Stroke::NONE
                })
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(label)
                                .color(if selected { p.accent } else { p.text })
                                .size(13.5)
                                .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if tab == TipTab::MyPen && upd > 0 {
                                pill(ui, &if upd == 1 { "1 Update".into() } else { format!("{upd} Updates") }, p.warn, p.warn_soft);
                            } else if let Some(b) = &badge {
                                let (fg, bg) = if warn_hl {
                                    (p.warn, p.warn_soft)
                                } else {
                                    (p.muted, p.surface_alt)
                                };
                                pill(ui, b, fg, bg);
                            }
                        });
                    });
                })
                .response
                .interact(egui::Sense::click());
            if resp.clicked() {
                self.tab = tab;
                if tab == TipTab::MyPen && upd > 0 {
                    self.flash_update = Some(Instant::now() + Duration::from_millis(2400));
                }
            }
        }

        // Bottom-pinned active tiptoi pen card.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            card_frame(p).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(pen) = self.pen().cloned() {
                        ui.horizontal(|ui| {
                            pill(ui, t("CONNECTED", "VERBUNDEN"), p.success, p.success_soft);
                            if crate::pen::Pen::writing() {
                                pill(ui, t("Writing", "Schreibt"), p.danger, p.danger_soft);
                            } else if crate::pen::Pen::mounted_read_only(&pen.root) == Some(true) {
                                pill(ui, t("Safe to unplug", "Kann abgezogen werden"), p.success, p.success_soft);
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(pen.display_name()).strong());
                        ui.label(
                            egui::RichText::new(format!("{} · {}", pen.log.rev.label(), pen.log.firmware))
                                .size(11.5)
                                .color(p.muted),
                        );
                        if let Some((total, free)) = pen.space_at_open {
                            let used = total.saturating_sub(free);
                            let frac = if total > 0 { used as f32 / total as f32 } else { 0.0 };
                            ui.add_space(4.0);
                            ui.add(egui::ProgressBar::new(frac).desired_height(6.0));
                            ui.label(
                                egui::RichText::new(tf!("{} free of {}", "{} frei von {}", human(free), human(total)))
                                    .size(11.5)
                                    .color(p.muted),
                            );
                        }
                    } else {
                        pill(ui, t("NO TIPTOI PEN", "KEIN TIPTOI-STIFT"), p.muted, p.surface_alt);
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(t("Connect a tiptoi pen via USB and switch it on.", "tiptoi-Stift per USB anschließen und einschalten."))
                                .size(12.0)
                                .color(p.muted),
                        );
                    }
                });
            });
        });
    }

    // ------------------------------------------------------------ content

    pub fn ui(&mut self, ui: &mut egui::Ui, p: &Palette, covers: &mut Covers) {
        if let Some((ok, msg, at)) = self.banner.clone()
            && at.elapsed() < Duration::from_secs(12)
        {
            let (fg, bg) = if ok { (p.success, p.success_soft) } else { (p.danger, p.danger_soft) };
            egui::Frame::NONE
                .fill(bg)
                .stroke(egui::Stroke::new(1.0_f32, fg.linear_multiply(0.5)))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&msg).color(fg).strong()).wrap());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button(t("Dismiss", "Ausblenden")).clicked() {
                                self.banner = None;
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }
        match self.tab {
            TipTab::MyPen => self.my_pen(ui, p, covers),
            TipTab::Catalog => self.catalog_view(ui, p, covers),
            TipTab::Backups => self.backups(ui, p),
        }
    }

    pub fn job_bar(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let queued: Vec<String> = self.queued.iter().map(|(_, l, _)| l.clone()).collect();
        let mut cancel_all = false;
        let Some(j) = &self.job else { return };
        let cancel = j.cancel.clone();
        let speed = j.speed_bps();
        let stall = j.stalled_for();
        let eta = j.eta_secs();
        let frac = if j.total > 0 { j.pos as f32 / j.total as f32 } else { 0.0 };
        card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&j.label).strong());
                pill(ui, &j.phase.short_label(), p.accent, p.accent_soft);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button(t("Cancel", "Abbrechen")).clicked() {
                        cancel.store(true, Ordering::Relaxed);
                        cancel_all = true;
                    }
                    if let Some(secs) = eta {
                        ui.label(egui::RichText::new(tf!("ETA {secs}s", "noch {secs} s")).color(p.muted).size(12.0));
                    }
                    if speed > 1.0 {
                        ui.label(
                            egui::RichText::new(format!("{}/s", human(speed as u64)))
                                .color(p.muted)
                                .size(12.0),
                        );
                    }
                });
            });
            ui.add(egui::ProgressBar::new(frac).show_percentage().text(format!(
                "{} / {}",
                human(j.pos),
                human(j.total)
            )));
            // What runs side by side right now, and what comes next.
            let running = j.running();
            if !running.is_empty() {
                let shown: Vec<&str> = running.iter().take(4).copied().collect();
                let more = running.len().saturating_sub(shown.len());
                let mut line = shown.join("  ·  ");
                if more > 0 {
                    line.push_str(&tf!("  ·  {more} more", "  ·  {more} weitere"));
                }
                ui.label(egui::RichText::new(line).size(11.5).color(p.muted));
            }
            if !queued.is_empty() {
                ui.label(egui::RichText::new(tf!("Next: {}", "Danach: {}", queued.join(", "))).size(11.5).color(p.muted));
            }
            if let Some(d) = stall {
                let phase_secs = j.started.elapsed().as_secs_f32();
                if let Some(msg) = tiptoi_stall_note(
                    &j.phase,
                    d.as_secs_f32(),
                    phase_secs,
                    speed,
                    j.host.as_deref(),
                ) {
                    ui.label(egui::RichText::new(msg).color(p.warn).size(12.0));
                }
            }
        });
        // Cancel means stop: what was waiting goes too.
        if cancel_all {
            self.queued.clear();
            self.pending.clear();
        }
    }

    fn no_pen(&self, ui: &mut egui::Ui, p: &Palette) -> bool {
        if self.pen().is_some() {
            return false;
        }
        card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading(t("No tiptoi pen connected", "Kein tiptoi-Stift angeschlossen"));
            ui.label(
                egui::RichText::new(
                    "Connect a tiptoi pen with its USB cable and switch it on. Otter mounts it read-only while idle and shows it here.",
                )
                .color(p.muted),
            );
        });
        true
    }

    fn my_pen(&mut self, ui: &mut egui::Ui, p: &Palette, covers: &mut Covers) {
        if self.no_pen(ui, p) {
            return;
        }
        // Nothing waits for a running job: new titles join it, other actions queue behind it.
        let busy = false;
        let pending = self.pending_here();
        let pen = self.pen().cloned().unwrap();
        let outdated: Vec<Product> = self.outdated().into_iter().filter(|p| !pending.contains(&p.name)).collect();
        let junk_bytes: u64 = self.junk.iter().map(|(_, s)| *s).sum();
        let junk_count = self.junk.len();
        let mut import_paths = Vec::new();
        let mut clean_now = false;

        card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(pen.display_name()).size(20.0).strong());
                        pill(ui, pen.log.rev.label(), p.accent, p.accent_soft);
                        if pen.log.rev.supports_create() {
                            pill(ui, t("CREATE mic", "CREATE-Mikrofon"), p.success, p.success_soft);
                        }
                    });
                    ui.label(
                        egui::RichText::new(format!(
                            "Firmware {}   Build {}   {}",
                            pen.log.firmware,
                            pen.log.build,
                            pen.root.display()
                        ))
                        .color(p.muted),
                    );
                    if let Some((total, free)) = pen.space_at_open {
                        let used = total.saturating_sub(free) as f32 / total.max(1) as f32;
                        ui.add(
                            egui::ProgressBar::new(used)
                                .desired_width(320.0)
                                .text(tf!("{} free of {}", "{} frei von {}", human(free), human(total))),
                        );
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!busy, egui::Button::new(t("Eject", "Auswerfen"))).clicked() {
                        self.start(t("Ejecting the pen", "Werfe den Stift aus"), Job::Eject);
                    }
                    if ui.add_enabled(!busy, egui::Button::new(t("Back up", "Sichern"))).clicked() {
                        self.start(t("Backing up the pen", "Sichere den Stift"), Job::Backup(self.backup_dir.clone()));
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new(t("Check titles", "Titel prüfen")))
                        .on_hover_text(t("Reads every title and finds cut-off or damaged files", "Liest alle Titel und findet abgeschnittene oder beschädigte Dateien"))
                        .clicked()
                    {
                        self.start(t("Checking titles", "Prüfe Titel"), Job::Check);
                    }
                    if ui.add_enabled(!busy, egui::Button::new(t("Import .gme…", ".gme importieren…"))).clicked()
                        && let Some(files) = rfd::FileDialog::new()
                            .add_filter("tiptoi audio", &["gme", "GME"])
                            .pick_files()
                    {
                        import_paths = files;
                    }
                    if junk_count > 0
                        && ui
                            .add_enabled(!busy, egui::Button::new(tf!("Clean junk ({})", "Reste entfernen ({})", human(junk_bytes))))
                            .clicked()
                    {
                        clean_now = true;
                    }
                    if !outdated.is_empty() {
                        // Blinks for a moment after a click on the "Updates" badge.
                        let now = Instant::now();
                        let mut btn = primary_button(p, &tf!("Update all ({})", "Alle aktualisieren ({})", outdated.len()));
                        if let Some(until) = self.flash_update.filter(|u| now < *u) {
                            ui.ctx().request_repaint_after(Duration::from_millis(60));
                            if ((until - now).as_millis() / 300).is_multiple_of(2) {
                                btn = btn.fill(p.warn).stroke(egui::Stroke::new(2.0_f32, p.text));
                            }
                        }
                        if ui.add_enabled(!busy, btn).clicked() {
                            self.flash_update = None;
                            self.start(t("Updating titles", "Aktualisiere Titel"), Job::Update(outdated.clone()));
                        }
                    }
                });
            });
        });

        if !import_paths.is_empty() {
            self.import_files(import_paths);
        } else if clean_now {
            self.start(t("Removing junk and .part files", "Entferne Reste und .part-Dateien"), Job::CleanJunk);
        }

        ui.add_space(8.0);
        if self.titles.is_empty() {
            ui.label(egui::RichText::new(t("No titles on this pen yet. Pick some in the tiptoi catalog or drop .gme files here.", "Noch keine Titel auf dem Stift. Im tiptoi-Katalog aussuchen oder .gme-Dateien hierher ziehen.")).color(p.muted));
            return;
        }
        let broken: Vec<(String, Option<Product>)> = self
            .titles
            .iter()
            .filter(|t| self.damage_of(&t.file).is_some())
            .map(|t| (t.file.clone(), self.catalog.as_ref().and_then(|c| c.match_installed(t)).cloned()))
            .collect();
        if !broken.is_empty() {
            let fixable: Vec<Product> = broken
                .iter()
                .filter_map(|(_, k)| k.clone())
                .filter(|k| !pending.contains(&k.name))
                .collect();
            let mut fix_all = false;
            egui::Frame::NONE
                .fill(p.danger_soft)
                .stroke(egui::Stroke::new(1.0_f32, p.danger.linear_multiply(0.5)))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(if broken.len() == 1 {
                                t(
                                    "1 damaged title: the pen cannot play it. Download it again or delete it.",
                                    "1 beschädigter Titel: Der Stift kann ihn nicht abspielen. Neu laden oder löschen.",
                                )
                                .to_string()
                            } else {
                                tf!(
                                    "{} damaged titles: the pen cannot play them. Download them again or delete them.",
                                    "{} beschädigte Titel: Der Stift kann sie nicht abspielen. Neu laden oder löschen.",
                                    broken.len()
                                )
                            })
                            .color(p.danger)
                            .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !fixable.is_empty()
                                && ui
                                    .add_enabled(!busy, primary_button(p, &tf!("Download all again ({})", "Alle neu laden ({})", fixable.len())))
                                    .clicked()
                            {
                                fix_all = true;
                            }
                        });
                    });
                });
            if fix_all {
                self.start(t("Downloading damaged titles again", "Lade beschädigte Titel neu"), Job::Update(fixable));
            }
            ui.add_space(8.0);
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.pen_query)
                    .hint_text(t("Search titles on the pen", "Titel auf dem Stift suchen"))
                    .desired_width(280.0),
            );
            if !self.pen_query.is_empty() && ui.small_button(t("Clear", "Leeren")).clicked() {
                self.pen_query.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if self.grid_view { t("List", "Liste") } else { t("Grid", "Kacheln") }).clicked() {
                    self.grid_view = !self.grid_view;
                }
            });
        });
        ui.add_space(8.0);

        let pq = self.pen_query.to_lowercase();
        let cat = self.catalog.clone();
        let items: Vec<(Installed, Option<Product>)> = self
            .titles
            .iter()
            .filter(|t| crate::search::matches(&pq, t.stem()))
            .map(|t| (t.clone(), cat.as_ref().and_then(|c| c.match_installed(t)).cloned()))
            .collect();
        let damage: HashMap<String, tiptoi::Damage> = items
            .iter()
            .filter_map(|(t, _)| self.damage_of(&t.file).map(|d| (t.file.clone(), d.clone())))
            .collect();
        let mut act: Option<Act> = None;
        let confirm = &mut self.confirm_delete;
        let articles = self.articles.as_ref();
        let mut title_ui = |ui: &mut egui::Ui, (t, known): &(Installed, Option<Product>), card_w: Option<f32>| {
            let name = known.as_ref().map(|k| k.name.as_str()).unwrap_or(t.stem());
            let key = cover_key(articles, covers, name);
            let broken = damage.get(&t.file);
            // A damaged title is fixed by downloading it again, like an update.
            let outdated = title_outdated(t, cat.as_ref()) || (broken.is_some() && known.is_some());
            let sub = format!("{} · {}", category_label(t, known.as_ref()), human(t.size));
            let mut buttons = |ui: &mut egui::Ui| {
                let in_work = busy || known.as_ref().is_some_and(|k| pending.contains(&k.name));
                if in_work {
                    pill(ui, crate::lang::t("In progress", "In Arbeit"), p.accent, p.accent_soft);
                } else if let Some(a) = title_buttons(ui, p, t, known.as_ref(), outdated, broken.is_some(), busy, confirm) {
                    act = Some(a);
                }
            };
            match card_w {
                Some(w) => covers::card(ui, p, covers, &key, (&display_title(t), &sub), w, |ui| {
                    status_pills(ui, p, t, known.as_ref(), outdated, broken, cat.is_some());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| buttons(ui));
                }),
                None => covers::row(
                    ui,
                    p,
                    covers,
                    &key,
                    &display_title(t),
                    |ui| {
                        ui.label(egui::RichText::new(&sub).size(11.5).color(p.muted));
                        status_pills(ui, p, t, known.as_ref(), outdated, broken, cat.is_some());
                    },
                    |ui| buttons(ui),
                ),
            }
        };
        if self.grid_view {
            covers::grid(ui, &items, |ui, it, w| title_ui(ui, it, Some(w)));
        } else {
            covers::list(ui, &items, |ui, it| title_ui(ui, it, None));
        }
        match act {
            Some(Act::Delete(f)) => {
                self.confirm_delete = None;
                self.start(&tf!("Deleting {f}", "Lösche {f}"), Job::Delete(f));
            }
            Some(Act::Update(pr)) => self.start(&tf!("Updating {}", "Aktualisiere {}", pr.name), Job::Update(vec![pr])),
            None => {}
        }
    }

    fn catalog_view(&mut self, ui: &mut egui::Ui, p: &Palette, covers: &mut Covers) {
        let Some(cat) = self.catalog.clone() else {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(t("Loading tiptoi catalog…", "Lade tiptoi-Katalog…")).color(p.muted));
                if self.catalog_loading {
                    ui.spinner();
                }
            });
            if let Some(e) = &self.catalog_error {
                ui.colored_label(p.danger, tf!("Catalog: {e}", "Katalog: {e}"));
                if ui.button(t("Retry", "Erneut versuchen")).clicked() {
                    self.load_catalog(true);
                }
            }
            return;
        };

        let mut cats: BTreeSet<String> = BTreeSet::new();
        for pr in &cat.products {
            cats.insert(pr.category().to_string());
        }

        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text(t("Search titles (e.g. bauernhof)", "Titel suchen (z. B. bauernhof)"))
                    .desired_width(250.0),
            );
            for (f, l) in [
                (Filter::All, t("All", "Alle")),
                (Filter::NotOnPen, t("Not on pen", "Nicht auf dem Stift")),
                (Filter::OnPen, t("On pen", "Auf dem Stift")),
                (Filter::Updates, t("Updates", "Updates")),
            ] {
                ui.selectable_value(&mut self.filter, f, l);
            }
            egui::ComboBox::from_id_salt("tiptoi_cat_filter")
                .selected_text(if self.category == "All" { t("All", "Alle") } else { self.category.as_str() })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.category, "All".into(), t("All", "Alle"));
                    for c in &cats {
                        ui.selectable_value(&mut self.category, c.clone(), c);
                    }
                });
            if ui.button(t("Refresh", "Neu laden")).clicked() {
                self.load_catalog(true);
            }
            if ui.button(if self.grid_view { t("List", "Liste") } else { t("Grid", "Kacheln") }).clicked() {
                self.grid_view = !self.grid_view;
            }
            if self.catalog_loading {
                ui.spinner();
            }
        });
        if let Some(e) = &self.catalog_error {
            ui.colored_label(p.danger, tf!("Catalog: {e}", "Katalog: {e}"));
        }
        ui.add_space(8.0);

        // Nothing waits for a running job: new titles join it, other actions queue behind it.
        let busy = false;
        let pending = self.pending_here();
        let active_pen = self.pen().cloned();
        let have_pen = active_pen.is_some();
        let supports_create = active_pen.as_ref().is_none_or(|x| x.log.rev.supports_create());
        // Product name -> the first installed title it matches, worked out once per frame.
        let mut on_pen: HashMap<&str, &Installed> = HashMap::new();
        for t in &self.titles {
            if let Some(m) = cat.match_installed(t) {
                on_pen.entry(m.name.as_str()).or_insert(t);
            }
        }
        // (product, installed title if any, outdated)
        let rows: Vec<(Product, bool, bool)> = cat
            .search(&self.query)
            .into_iter()
            .filter(|pr| self.category == "All" || pr.category() == self.category)
            .filter_map(|pr| {
                let on = on_pen.get(pr.name.as_str());
                let outdated = on.is_some_and(|t| t.date().is_some_and(|d| d < pr.version.as_str()));
                let keep = match self.filter {
                    Filter::All => true,
                    Filter::NotOnPen => on.is_none(),
                    Filter::OnPen => on.is_some(),
                    Filter::Updates => outdated,
                };
                keep.then(|| (pr.clone(), on.is_some(), outdated))
            })
            .collect();
        ui.label(egui::RichText::new(tf!("{} title(s)", "{} Titel", rows.len())).size(11.5).color(p.muted));
        ui.add_space(4.0);
        let mut install = None;
        let articles = self.articles.as_ref();
        let mut product_ui = |ui: &mut egui::Ui, (pr, on, outdated): &(Product, bool, bool), card_w: Option<f32>| {
            let key = cover_key(articles, covers, &pr.name);
            let title = pr.name.replace('_', " ");
            let sub = format!("{} · {}", pr.category(), pretty_date(&pr.version));
            let pills = |ui: &mut egui::Ui| {
                if *on && !*outdated {
                    pill(ui, t("On pen", "Auf dem Stift"), p.success, p.success_soft);
                }
                if pr.is_create() && !supports_create {
                    pill(ui, t("Needs CREATE pen", "Braucht CREATE-Stift"), p.warn, p.warn_soft);
                }
            };
            let mut buttons = |ui: &mut egui::Ui| {
                if pending.contains(&pr.name) {
                    pill(ui, t("In progress", "In Arbeit"), p.accent, p.accent_soft);
                } else if *outdated {
                    if ui.add_enabled(!busy, primary_button(p, t("Update", "Aktualisieren"))).clicked() {
                        install = Some(pr.clone());
                    }
                } else if !*on && ui.add_enabled(!busy && have_pen, primary_button(p, t("Install", "Installieren"))).clicked() {
                    install = Some(pr.clone());
                }
            };
            match card_w {
                Some(w) => covers::card(ui, p, covers, &key, (&title, &sub), w, |ui| {
                    pills(ui);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| buttons(ui));
                }),
                None => covers::row(
                    ui,
                    p,
                    covers,
                    &key,
                    &title,
                    |ui| {
                        ui.label(egui::RichText::new(&sub).size(11.5).color(p.muted));
                        pills(ui);
                    },
                    |ui| buttons(ui),
                ),
            }
        };
        if self.grid_view {
            covers::grid(ui, &rows, |ui, it, w| product_ui(ui, it, Some(w)));
        } else {
            covers::list(ui, &rows, |ui, it| product_ui(ui, it, None));
        }
        if let Some(pr) = install {
            self.start(&tf!("Installing {}", "Installiere {}", pr.name), Job::Install(vec![pr]));
        }
    }

    fn backups(&mut self, ui: &mut egui::Ui, p: &Palette) {
        // Actions clicked while a job runs queue behind it.
        let busy = false;
        let active = self.pen().cloned();
        let cat_fw = self.catalog.as_ref().and_then(|c| c.firmware.clone());

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Active pen hardware + firmware status.
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new(t("Pen Hardware & Firmware", "Stift-Hardware & Firmware")).strong().size(16.0));
                ui.add_space(4.0);
                if let Some(pen) = &active {
                    ui.label(tf!("Serial: {}   Revision: {}", "Seriennummer: {}   Revision: {}", pen.log.serial, pen.log.rev.label()));
                    ui.label(tf!("Firmware: {}   Language: {}   MCU: {}   CREATE mic: {}", "Firmware: {}   Sprache: {}   MCU: {}   CREATE-Mikrofon: {}",
                        pen.log.firmware,
                        pen.log.language,
                        pen.log.build,
                        if pen.log.rev.supports_create() { "yes" } else { "no" }
                    ));
                    ui.add_space(6.0);
                    match pen.firmware_status(cat_fw.as_ref()) {
                        FirmwareStatus::UpToDate { pen_fw } => {
                            pill(ui, &tf!("Firmware {pen_fw} up to date", "Firmware {pen_fw} ist aktuell"), p.success, p.success_soft);
                        }
                        FirmwareStatus::UpdateAvailable { pen_fw, new_fw, target_file } => {
                            ui.horizontal(|ui| {
                                pill(ui, &tf!("Update {pen_fw} -> {new_fw} ({target_file})", "Update {pen_fw} → {new_fw} ({target_file})"), p.warn, p.warn_soft);
                                if ui.add_enabled(!busy, primary_button(p, t("Stage firmware update", "Firmware-Update aufspielen"))).clicked()
                                    && let Some(fw) = cat_fw.clone()
                                {
                                    self.start(&tf!("Staging firmware {new_fw}", "Spiele Firmware {new_fw} auf"), Job::StageFirmware(fw));
                                }
                            });
                        }
                        FirmwareStatus::DifferentGeneration { pen_fw, catalog_fw, pen_rev } => {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Public catalog firmware {catalog_fw} is for REV12 (6E) pens and does not match {} ({pen_fw}); safely disabled.",
                                    pen_rev.label()
                                ))
                                .color(p.muted),
                            );
                        }
                        FirmwareStatus::Unknown => {
                            ui.label(egui::RichText::new(t("Firmware status unknown.", "Firmware-Stand unbekannt.")).color(p.muted));
                        }
                    }
                } else {
                    ui.label(egui::RichText::new(t("No tiptoi pen connected right now.", "Gerade ist kein tiptoi-Stift angeschlossen.")).color(p.muted));
                }
            });

            ui.add_space(10.0);

            // Backup folder + actions.
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new(t("Backup folder", "Sicherungsordner")).strong().size(15.0));
                ui.label(egui::RichText::new(self.backup_dir.display().to_string()).color(p.muted));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!busy && active.is_some(), primary_button(p, t("Back up active pen", "Aktiven Stift sichern"))).clicked() {
                        self.start(t("Backing up the pen", "Sichere den Stift"), Job::Backup(self.backup_dir.clone()));
                    }
                    if ui.button(t("Choose folder", "Ordner wählen")).clicked()
                        && let Some(d) = rfd::FileDialog::new().set_directory(&self.backup_dir).pick_folder()
                    {
                        self.backup_dir = d;
                        self.backups_cache = tiptoi::list_all_backups(&self.backup_dir);
                    }
                    if ui.button(t("Open folder", "Ordner öffnen")).clicked() {
                        let _ = std::fs::create_dir_all(&self.backup_dir);
                        open_path(&self.backup_dir);
                    }
                });
            });

            ui.add_space(10.0);

            // Known pens history (useful when swapping 2 pens on 1 cable).
            let tip_known: Vec<&KnownPen> = self
                .known_cache
                .iter()
                .filter(|k| k.kind == PenKind::Tiptoi)
                .collect();
            if !tip_known.is_empty() {
                card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new(t("Known tiptoi Pens (single-cable history)", "Bekannte tiptoi-Stifte")).strong());
                    ui.add_space(4.0);
                    for k in tip_known {
                        let online = self.pens.iter().any(|x| x.key() == k.id);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(&k.label).strong());
                            pill(
                                ui,
                                if online { "connected" } else { "offline" },
                                if online { p.success } else { p.muted },
                                if online { p.success_soft } else { p.surface_alt },
                            );
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} · fw {} · last backup {}",
                                    k.rev.label(),
                                    k.firmware,
                                    k.last_backup.as_deref().unwrap_or("none")
                                ))
                                .color(p.muted)
                                .size(12.0),
                            );
                        });
                    }
                });
                ui.add_space(10.0);
            }

            ui.label(egui::RichText::new(t("Saved Backups", "Gespeicherte Sicherungen")).strong());
            ui.add_space(4.0);
            if self.backups_cache.is_empty() {
                ui.label(egui::RichText::new(t("No backups saved in this folder yet.", "In diesem Ordner gibt es noch keine Sicherungen.")).color(p.muted));
            }
            let mut restore = None;
            for b in &self.backups_cache {
                card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(format!("{} / {}", b.serial, b.folder_name)).strong());
                            if let Some(m) = &b.manifest {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} file(s), {} · fw {} ({})",
                                        m.files,
                                        human(m.bytes),
                                        m.firmware,
                                        m.rev.label()
                                    ))
                                    .size(12.0)
                                    .color(p.muted),
                                );
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add_enabled(!busy && active.is_some(), egui::Button::new(t("Restore missing", "Fehlende zurückspielen"))).clicked() {
                                restore = Some(b.dir.clone());
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }
            if let Some(dir) = restore {
                self.start(t("Restoring titles", "Spiele Titel zurück"), Job::Restore(dir));
            }
        });
    }
}

fn tiptoi_stall_note(
    phase: &Phase,
    stalled_secs: f32,
    phase_secs: f32,
    _speed_bps: f64,
    host: Option<&str>,
) -> Option<String> {
    match phase {
        Phase::FlushingFlash if phase_secs >= 1.0 => Some(tf!("Flushing to the pen ({phase_secs:.1}s) — do not unplug.", "Schreibe auf den Stift ({phase_secs:.1} s) – nicht abziehen."
        )),
        Phase::Retrying { attempt, max, reason } => Some(tf!("Retrying ({attempt}/{max}) after {reason}; the download resumes where it stopped.", "Neuer Versuch ({attempt}/{max}) nach {reason}; der Download macht dort weiter, wo er stand."
        )),
        Phase::Downloading { .. } => Some(tf!("No data from {} for {stalled_secs:.0}s.", "Seit {stalled_secs:.0} s keine Daten von {}.",
            host.unwrap_or("the server")
        )),
        Phase::WritingToPen => Some(tf!("Pen write paused for {stalled_secs:.0}s.", "Schreiben auf den Stift pausiert seit {stalled_secs:.0} s.")),
        _ => None,
    }
}

fn open_path(p: &std::path::Path) {
    #[cfg(target_os = "linux")]
    let cmd = "xdg-open";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(windows)]
    let cmd = "explorer";
    let _ = std::process::Command::new(cmd).arg(p).spawn();
}

enum Act {
    Delete(String),
    Update(Product),
}

fn display_title(t: &Installed) -> String {
    t.stem().replace('_', " ")
}

fn category_label(t: &Installed, known: Option<&Product>) -> &'static str {
    known.map(|k| k.category()).unwrap_or_else(|| tiptoi::category_of(t.stem()))
}

fn title_outdated(t: &Installed, cat: Option<&Catalog>) -> bool {
    cat.is_some_and(|c| t.outdated(c))
}

/// "2015-03-27" from the yyyymmdd version date.
fn pretty_date(d: &str) -> String {
    if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..])
    } else {
        d.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn status_pills(
    ui: &mut egui::Ui,
    p: &Palette,
    item: &Installed,
    known: Option<&Product>,
    outdated: bool,
    damage: Option<&tiptoi::Damage>,
    have_cat: bool,
) {
    if let Some(d) = item.date() {
        pill(ui, &pretty_date(d), p.muted, p.surface_alt);
    }
    if let Some(d) = damage {
        ui.scope(|ui| pill(ui, t("Damaged", "Beschädigt"), p.danger, p.danger_soft))
            .response
            .on_hover_text(d.describe());
        return;
    }
    match known {
        Some(k) if outdated => pill(ui, &tf!("New: {}", "Neu: {}", pretty_date(&k.version)), p.warn, p.warn_soft),
        Some(_) => pill(ui, t("Up to date", "Aktuell"), p.success, p.success_soft),
        None if have_cat => pill(ui, t("Not in catalog", "Nicht im Katalog"), p.muted, p.surface_alt),
        None => {}
    }
}

/// Remove (with confirmation) and, for outdated titles, Update. Right-to-left layouts.
#[allow(clippy::too_many_arguments)]
fn title_buttons(
    ui: &mut egui::Ui,
    p: &Palette,
    item: &Installed,
    known: Option<&Product>,
    outdated: bool,
    damaged: bool,
    busy: bool,
    confirm: &mut Option<String>,
) -> Option<Act> {
    let mut act = None;
    ui.add_enabled_ui(!busy, |ui| {
        if super::delete_buttons(ui, p, confirm, &item.file) {
            act = Some(Act::Delete(item.file.clone()));
        }
        if let (Some(k), true) = (known, outdated)
            && confirm.as_deref() != Some(item.file.as_str())
            && ui.add(primary_button(p, if damaged { t("Download again", "Neu laden") } else { t("Update", "Aktualisieren") })).clicked()
        {
            act = Some(Act::Update(k.clone()));
        }
    });
    act
}

/// Cover key for a title, requested once; empty (placeholder tile) without an article number.
fn cover_key(articles: Option<&tiptoi::Articles>, covers: &mut Covers, name: &str) -> String {
    let Some(art) = articles.and_then(|a| a.for_title(name)) else {
        return String::new();
    };
    let key = format!("tiptoi-{art}");
    covers.request(&key, None, Some(tiptoi::cover_url(art)));
    key
}
