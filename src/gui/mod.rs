mod covers;
mod theme;
mod tiptoi;
mod worker;
#[cfg(test)]
mod tests;

use crate::lang::{t, tf};
use crate::mid5;
use crate::index;
use crate::pen::{Book, human};
use crate::progress::{LogLevel, Phase, ProgressEvent, TaskId};
use crate::sync::FullPlan;
use crate::updater::{APP_VERSION, AppConfig, UpdateInfo};
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use theme::{Palette, apply_theme, card_frame, pill, primary_button};
use worker::{Command, PenSnapshot, ServerVersions, Worker, WorkerMsg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    OnPen,
    Catalog,
    Transfers,
    Music,
    Device,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PenPresenceFilter {
    All,
    NotOnPen,
    OnPen,
}

struct TaskState {
    label: String,
    phase: Phase,
    pos: u64,
    total: u64,
    started: Instant,
    samples: VecDeque<(Instant, u64)>,
    finished: Option<(bool, String, Duration)>,
    /// Last 10 % step written to the debug log, so progress is logged sparsely.
    logged_step: u64,
}

impl TaskState {
    /// Writes a progress line to the debug log at every 10 % step.
    fn log_progress(&mut self) {
        if self.total == 0 {
            return;
        }
        let step = (self.pos.min(self.total) * 10 / self.total).min(10);
        if step > self.logged_step {
            self.logged_step = step;
            crate::diag::info(format!(
                "task '{}': {}% ({} / {}, {}/s)",
                self.label,
                step * 10,
                human(self.pos),
                human(self.total),
                human(self.speed_bps() as u64)
            ));
        }
    }
}

impl TaskState {
    /// Speed over the last few seconds, measured up to now: when data stops
    /// arriving (a pen that hangs), it falls towards 0 instead of freezing at
    /// the last value.
    fn speed_bps(&self) -> f64 {
        if self.samples.len() < 2 || self.finished.is_some() {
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

    /// How long a pen write has had no progress, once that is noticeable.
    fn stalled_for(&self) -> Option<Duration> {
        if self.finished.is_some()
            || !matches!(self.phase, Phase::WritingToPen | Phase::FlushingFlash)
        {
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

/// Why a screenshot was requested: the user opened the report window, or a
/// task failed and a report is being prepared on its own.
enum CaptureFor {
    Manual,
    Auto(String),
}

#[derive(Default)]
struct ReportUi {
    /// Failures since the last report; the warning triangle shows their count.
    unreported: Vec<String>,
    /// Errors already filed automatically this session (no duplicate issues).
    auto_sent: HashSet<String>,
    want_capture: Option<CaptureFor>,
    capture_requested: bool,
    window_open: bool,
    title: String,
    note: String,
    preview: String,
    screenshot: Option<Vec<u8>>,
    shot_tex: Option<egui::TextureHandle>,
    saved_dir: Option<PathBuf>,
    status: Option<(bool, String)>,
    /// A report waiting for the one-time "send automatically?" answer.
    pending: Option<crate::report::Report>,
    /// Since when the "thank you" otter is shown (after a report was sent by hand).
    thanks: Option<Instant>,
    thanks_tex: Option<egui::TextureHandle>,
}

/// Recordings backup: the library index and what is selected.
#[derive(Default)]
struct RecUi {
    entries: Vec<crate::recordings::Entry>,
    error: Option<String>,
    sel_pen: BTreeSet<String>,
    sel_lib: BTreeSet<String>,
    replace: bool,
    /// An automatic backup is running.
    auto_running: bool,
    /// Recordings (pen, place, size, date) an automatic backup already tried this session.
    auto_tried: BTreeSet<(String, String, u64, i64)>,
    /// Recordings the user answered "Not now" for, this session.
    not_now: BTreeSet<(String, String, u64, i64)>,
}

impl RecUi {
    fn reload(&mut self, cfg: &AppConfig) {
        match crate::recordings::Library::open(&cfg.recordings_dir()) {
            Ok(lib) => {
                self.entries = lib.entries().to_vec();
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        let files: BTreeSet<&String> = self.entries.iter().map(|e| &e.file).collect();
        self.sel_lib.retain(|f| files.contains(f));
    }

    fn backed_up(&self, pen: &str, r: &crate::recordings::PenRec) -> bool {
        self.entries
            .iter()
            .any(|e| e.pen == pen && e.rel == r.rel && e.size == r.size && e.mtime == r.mtime)
    }
}

struct LogLine {
    time: String,
    level: LogLevel,
    text: String,
}

/// Starts the updated program and ends this one. The pen goes back to
/// read-only first, so it is safe to unplug while Otter restarts.
fn restart_into(exe: &std::path::Path) -> Result<(), String> {
    use std::process::Stdio;
    crate::pen::Pen::settle();
    let mut cmd = std::process::Command::new(exe);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS: no console window for the restarted GUI.
        cmd.creation_flags(0x0000_0008);
    }
    match cmd.spawn() {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            let msg = format!("Could not start the updated Otter ({}): {e}. Start it again by hand.", exe.display());
            crate::diag::error(&msg);
            Err(msg)
        }
    }
}

fn report_title(error: &str) -> String {
    let one_line = error.lines().next().unwrap_or(error);
    let mut t: String = one_line.chars().take(90).collect();
    if one_line.chars().count() > 90 {
        t.push('…');
    }
    crate::report::redact(&format!("Error: {t}"))
}

const OTTER_THANKS_PNG: &[u8] = include_bytes!("../../assets/otter-thanks.png");

const OTTER_ICON_PNG: &[u8] = include_bytes!("../../assets/otter-icon-256.png");

fn load_window_icon() -> Option<Arc<egui::IconData>> {
    let img = image::load_from_memory(OTTER_ICON_PNG).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    }))
}

/// Wayland compositors (KWin, Mutter) ignore a window icon the app sets itself:
/// they look up the .desktop file whose name matches the window's app_id and
/// take its Icon=. So the window gets app_id "otter".
const APP_ID: &str = "otter";

/// Writes a desktop entry and icon when none is installed yet (tools/install.sh
/// normally does this), or when the entry points at a binary that is gone. An
/// existing, working entry is left alone, so a copy run from elsewhere does not
/// take it over.
#[cfg(target_os = "linux")]
fn install_desktop_entry() {
    // An AppImage runs from a temporary mount; the menu entry must start the AppImage itself.
    let exe = crate::updater::appimage_path().map(Ok).unwrap_or_else(std::env::current_exe);
    let (Some(data), Ok(exe)) = (dirs::data_dir(), exe) else {
        return;
    };
    let icon = data.join("icons/hicolor/256x256/apps/otter.png");
    let desktop = data.join("applications/otter.desktop");
    if !icon.exists() {
        if let Some(dir) = icon.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&icon, OTTER_ICON_PNG);
    }
    let working = std::fs::read_to_string(&desktop).ok().is_some_and(|text| {
        text.lines()
            .find_map(|l| l.strip_prefix("Exec="))
            .map(|e| std::path::Path::new(e.trim().trim_matches('"')).is_file())
            .unwrap_or(false)
    });
    if !working {
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Project Otter\n\
             Comment=Manager for SONiX-based reading pens\nExec=\"{}\"\nIcon=otter\n\
             Terminal=false\nCategories=Utility;\nStartupWMClass=otter\n",
            exe.display()
        );
        if let Some(dir) = desktop.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&desktop, entry);
    }
}

pub fn run(
    initial_pen: Option<PathBuf>,
    connections_override: Option<usize>,
) -> anyhow::Result<()> {
    let mut cfg = AppConfig::load();
    if let Some(c) = connections_override {
        cfg.connections = c.clamp(1, 16);
    }
    #[cfg(target_os = "linux")]
    install_desktop_entry();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Project Otter")
        .with_app_id(APP_ID)
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([960.0, 640.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    // Windows: wgpu (DirectX/Vulkan) first, OpenGL if that fails. Elsewhere: OpenGL.
    #[cfg(windows)]
    let renderers = [eframe::Renderer::Wgpu, eframe::Renderer::Glow];
    #[cfg(not(windows))]
    let renderers = [eframe::Renderer::Glow];
    let mut last_err = String::new();
    for renderer in renderers {
        let options = eframe::NativeOptions {
            viewport: viewport.clone(),
            renderer,
            ..Default::default()
        };
        let (cfg, initial_pen) = (cfg.clone(), initial_pen.clone());
        // Some renderers panic instead of failing when the graphics driver lacks a mode.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            eframe::run_native(
                "Project Otter",
                options,
                Box::new(move |cc| Ok(Box::new(OtterApp::new(cc, cfg, initial_pen)))),
            )
        }));
        match res {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => last_err = e.to_string(),
            Err(p) => {
                last_err = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "the window could not be created".into())
            }
        }
        crate::diag::warn(format!("GUI with {renderer:?} renderer failed: {last_err}"));
    }
    Err(anyhow::anyhow!("could not open the window: {last_err}"))
}

struct OtterApp {
    cfg: AppConfig,
    /// Which store/pen family is shown: BOOKii (Tessloff, Kondoo) or tiptoi.
    tiptoi_mode: bool,
    tip: tiptoi::TiptoiUi,
    dark_mode: bool,
    tab: Tab,
    worker: Worker,

    pen_override: Option<PathBuf>,
    pen: Option<PenSnapshot>,
    pen_error: Option<String>,
    bookii_pens: Vec<worker::BookiiPenBrief>,
    /// Pens of each family at the last poll; None until that family's first poll answered.
    prev_bookii_roots: Option<HashSet<PathBuf>>,
    prev_tiptoi_roots: Option<HashSet<PathBuf>>,
    bookii_polled: bool,
    last_pen_poll: Instant,
    auto_synced_root: Option<PathBuf>,
    server_versions: ServerVersions,

    catalog: Vec<index::Entry>,
    catalog_loading: bool,
    catalog_error: Option<String>,
    catalog_query: String,
    cat_show_kondoo: bool,
    cat_show_tessloff: bool,
    cat_publisher: String,
    cat_presence: PenPresenceFilter,
    grid_view: bool,

    pen_query: String,
    pen_type_filter: String,
    /// Inline delete confirmation keyed by MID (works cleanly inside scroll views).
    confirm_delete_mid: Option<String>,
    confirm_delete_music: Option<PathBuf>,

    plan: Option<FullPlan>,
    plan_loading: bool,
    plan_error: Option<String>,
    pending_auto_sync: bool,
    transfers_in_flight: usize,
    pen_jobs_in_flight: usize,
    /// Normalized 5-digit MIDs requested and not finished yet (keeps their buttons disabled).
    pending_mids: HashSet<String>,
    /// Pen actions waiting behind a running job.
    queued_cmds: VecDeque<(String, Command)>,

    tasks: BTreeMap<TaskId, TaskState>,
    logs: VecDeque<LogLine>,
    report: ReportUi,
    rec: RecUi,
    banner: Option<(bool, String, Instant)>,
    verify_rows: Vec<(String, String, String)>,

    covers: covers::Covers,
    logo_tex: Option<egui::TextureHandle>,

    app_update: Option<UpdateInfo>,
    app_update_status: Option<String>,
    app_updated_path: Option<PathBuf>,
    /// "Update now" was clicked: waiting for transfers to stop, then installing.
    app_update_pending: Option<UpdateInfo>,

    #[cfg(feature = "ble")]
    ble_running: bool,
    #[cfg(feature = "ble")]
    ble_status: String,
    #[cfg(feature = "ble")]
    ble_name_filter: String,
    #[cfg(feature = "ble")]
    ble_auto_open: bool,
    #[cfg(feature = "ble")]
    ble_events: VecDeque<(String, Option<String>, bool)>,
}

impl OtterApp {
    fn new(cc: &eframe::CreationContext<'_>, cfg: AppConfig, initial_pen: Option<PathBuf>) -> Self {
        crate::lang::set_german(cfg.language != "en");
        let ctx = cc.egui_ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        let tip_wake: Arc<dyn Fn() + Send + Sync> = {
            let c = cc.egui_ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let initial_is_tiptoi = initial_pen
            .as_deref()
            .is_some_and(crate::tiptoi::is_tiptoi_root);
        let tip_selected = if initial_is_tiptoi {
            initial_pen.as_ref().map(|p| p.display().to_string())
        } else {
            cfg.tiptoi_pen.clone()
        };
        let mut tip = tiptoi::TiptoiUi::new(tip_wake, tip_selected, cfg.tiptoi_backup_dir.clone(), cfg.parallel);
        if initial_is_tiptoi && let Some(root) = initial_pen.clone() {
            tip.pin(root);
        }
        tip.poll_pens();
        let tiptoi_mode = initial_is_tiptoi || cfg.store == "tiptoi";
        let worker = Worker::spawn(&cfg, wake);
        let cover_store = covers::Covers::new(worker.cmd_tx.clone());

        let bookii_init = if initial_is_tiptoi { None } else { initial_pen.clone() };
        let _ = worker.cmd_tx.send(Command::ScanPen(bookii_init.clone()));
        let _ = worker.cmd_tx.send(Command::LoadCatalog {
            refresh: false,
            with_kondoo: cfg.include_kondoo,
        });
        if cfg.auto_check_app_update && !cfg.update_url.trim().is_empty() {
            let _ = worker.cmd_tx.send(Command::CheckAppUpdate {
                url: cfg.update_url.clone(),
            });
        }

        let logo_tex = image::load_from_memory(OTTER_ICON_PNG).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let ci = egui::ColorImage::from_rgba_unmultiplied(size, &rgba.into_raw());
            cc.egui_ctx
                .load_texture("otter_logo", ci, egui::TextureOptions::LINEAR)
        });

        let mut app = Self {
            cfg,
            tiptoi_mode,
            tip,
            dark_mode: true,
            tab: Tab::OnPen,
            worker,
            pen_override: bookii_init,
            pen: None,
            pen_error: None,
            bookii_pens: Vec::new(),
            prev_bookii_roots: None,
            prev_tiptoi_roots: None,
            bookii_polled: false,
            last_pen_poll: Instant::now(),
            auto_synced_root: None,
            server_versions: ServerVersions {
                firmware: None,
                image: None,
            },
            catalog: vec![],
            catalog_loading: true,
            catalog_error: None,
            catalog_query: String::new(),
            cat_show_kondoo: true,
            cat_show_tessloff: true,
            cat_publisher: "All".into(),
            cat_presence: PenPresenceFilter::All,
            grid_view: true,
            pen_query: String::new(),
            pen_type_filter: "All".into(),
            confirm_delete_mid: None,
            confirm_delete_music: None,
            plan: None,
            plan_loading: false,
            plan_error: None,
            pending_auto_sync: false,
            transfers_in_flight: 0,
            pen_jobs_in_flight: 0,
            pending_mids: HashSet::new(),
            queued_cmds: VecDeque::new(),
            tasks: BTreeMap::new(),
            logs: VecDeque::new(),
            report: ReportUi::default(),
            rec: RecUi::default(),
            banner: None,
            verify_rows: vec![],
            covers: cover_store,
            logo_tex,
            app_update: None,
            app_update_status: None,
            app_updated_path: None,
            app_update_pending: None,
            #[cfg(feature = "ble")]
            ble_running: false,
            #[cfg(feature = "ble")]
            ble_status: t("Idle", "Bereit").into(),
            #[cfg(feature = "ble")]
            ble_name_filter: String::new(),
            #[cfg(feature = "ble")]
            ble_auto_open: true,
            #[cfg(feature = "ble")]
            ble_events: VecDeque::new(),
        };
        app.rec.reload(&app.cfg);
        if !app.cfg.recordings_backup_made && !app.rec.entries.is_empty() {
            app.cfg.recordings_backup_made = true;
            let _ = app.cfg.save();
        }
        app
    }

    /// The pen to scan again: the chosen folder, else the pen shown (not the first one found).
    fn rescan_root(&self) -> Option<PathBuf> {
        self.pen_override.clone().or_else(|| self.pen.as_ref().map(|s| s.root.clone()))
    }

    fn resolve_mid_label(&self, mid: &str) -> String {
        if let Some(e) = self.catalog.iter().find(|e| e.mid == mid) {
            return format!("{} ({mid})", e.title);
        }
        if let Some(pl) = &self.plan {
            if let Some(j) = pl
                .tess
                .jobs
                .iter()
                .find(|j| j.tbd_mid.as_deref() == Some(mid))
            {
                return j.label.clone();
            }
            if let Some((it, _)) = pl.kondoo.iter().find(|(it, _)| it.mid == mid) {
                return format!("{} ({mid})", it.title);
            }
        }
        format!("Book #{mid}")
    }

    fn plan_summary_lines(&self) -> Vec<String> {
        let Some(pl) = &self.plan else { return vec![] };
        let mut lines = vec![];
        for j in &pl.tess.jobs {
            lines.push(format!("{} ({}) - {}", j.label, human(j.size), j.reason));
        }
        for (it, why) in &pl.kondoo {
            lines.push(format!(
                "{} {} ({}) - {why}",
                it.mid,
                it.title,
                human(it.zip_len)
            ));
        }
        lines
    }

    fn push_log(&mut self, level: LogLevel, text: impl Into<String>) {
        let time = chrono::Local::now().format("%H:%M:%S").to_string();
        let text = text.into();
        crate::diag::log(
            match level {
                LogLevel::Warn => "WARN",
                LogLevel::Error => "ERROR",
                _ => "INFO",
            },
            format!("ui: {text}"),
        );
        self.logs.push_back(LogLine { time, level, text });
        while self.logs.len() > 300 {
            self.logs.pop_front();
        }
    }

    fn has_active_tasks(&self) -> bool {
        self.transfers_in_flight > 0
            || self.pen_jobs_in_flight > 0
            || self.tasks.values().any(|t| t.finished.is_none())
    }

    fn dispatch_pen_job(&mut self, label: String, cmd: Command) {
        if self.transfers_in_flight > 0 || self.pen_jobs_in_flight > 0 {
            self.queued_cmds.push_back((label, cmd));
            return;
        }
        self.start_command(cmd);
    }

    fn start_command(&mut self, cmd: Command) {
        match &cmd {
            Command::RunSync { .. } | Command::InstallFromCatalog { .. } => {
                self.transfers_in_flight += 1;
            }
            Command::CleanJunk { .. }
            | Command::AddMusic { .. }
            | Command::ImportLocalBooks { .. }
            | Command::ImportDropped { .. } => {
                self.pen_jobs_in_flight += 1;
            }
            _ => {}
        }
        let _ = self.worker.cmd_tx.send(cmd);
    }

    fn start_next_queued(&mut self) {
        if self.transfers_in_flight > 0 || self.pen_jobs_in_flight > 0 {
            return;
        }
        let Some((_, cmd)) = self.queued_cmds.pop_front() else {
            return;
        };
        let is_install = matches!(cmd, Command::InstallFromCatalog { .. });
        self.start_command(cmd);
        if is_install {
            // Multiple catalog installs can overlap while another kind waits its turn.
            while matches!(self.queued_cmds.front(), Some((_, Command::InstallFromCatalog { .. }))) {
                let (_, next) = self.queued_cmds.pop_front().unwrap();
                self.start_command(next);
            }
        }
    }

    fn trigger_check_updates(&mut self, auto_run: bool) {
        let Some(pen) = &self.pen else { return };
        self.plan_loading = true;
        self.plan_error = None;
        self.pending_auto_sync = auto_run;
        let _ = self.worker.cmd_tx.send(Command::CheckUpdates {
            pen: pen.root.clone(),
            no_software: !self.cfg.include_software_updates,
            no_kondoo: !self.cfg.include_kondoo,
        });
    }

    fn trigger_run_plan(&mut self) {
        let (Some(pen), Some(plan)) = (&self.pen, self.plan.clone()) else {
            return;
        };
        if plan.total_jobs() == 0 {
            self.banner = Some((
                true,
                "Everything on the pen is already up to date.".into(),
                Instant::now(),
            ));
            return;
        }
        for j in &plan.tess.jobs {
            if let Some(m) = &j.tbd_mid {
                self.pending_mids.insert(mid5(m));
            }
        }
        for (it, _) in &plan.kondoo {
            self.pending_mids.insert(mid5(&it.mid));
        }
        self.tab = Tab::Transfers;
        self.dispatch_pen_job(
            tf!("Pen sync ({})", "Stift-Sync ({})", plan.total_jobs()),
            Command::RunSync {
                pen: pen.root.clone(),
                plan,
                parallel: self.cfg.parallel,
                keep_cache: self.cfg.keep_cache,
            },
        );
    }

    fn dispatch_catalog_install(
        &mut self,
        pen_root: PathBuf,
        entries: Vec<index::Entry>,
        prefer_kondoo: Option<bool>,
        switch_tab: bool,
    ) {
        let entries: Vec<index::Entry> = entries
            .into_iter()
            .filter(|e| !self.pending_mids.contains(&mid5(&e.mid)))
            .collect();
        if entries.is_empty() {
            return;
        }
        let label = if entries.len() == 1 {
            tf!("Install {}", "Installiere {}", entries[0].title)
        } else {
            tf!("Install {} books", "{} Bücher installieren", entries.len())
        };
        for e in &entries {
            self.pending_mids.insert(mid5(&e.mid));
        }
        if switch_tab {
            self.tab = Tab::Transfers;
        }
        let cmd = Command::InstallFromCatalog {
            pen: pen_root,
            entries,
            prefer_kondoo,
            parallel: self.cfg.parallel,
            keep_cache: self.cfg.keep_cache,
        };
        if self.pen_jobs_in_flight > 0 {
            self.queued_cmds.push_back((label, cmd));
        } else {
            self.start_command(cmd);
        }
    }

    /// Immediately cancels any active download/copy for `book.mid`, removes it optimistically from UI, and deletes files.
    /// MIDs in commands that wait in the queue (not started, so nothing to wind down).
    fn queued_mids(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for (_, cmd) in &self.queued_cmds {
            match cmd {
                Command::InstallFromCatalog { entries, .. } => out.extend(entries.iter().map(|e| mid5(&e.mid))),
                Command::RunSync { plan, .. } => {
                    out.extend(plan.tess.jobs.iter().filter_map(|j| j.tbd_mid.as_deref().map(mid5)));
                    out.extend(plan.kondoo.iter().map(|(it, _)| mid5(&it.mid)));
                }
                _ => {}
            }
        }
        out
    }

    /// Cancels what runs and drops what waits. Running books stay "in progress" until their
    /// transfer has wound down (TransferDone), so a new click cannot revive the cancelled job.
    fn cancel_transfers(&mut self) {
        self.worker.cancel_active();
        for m in self.queued_mids() {
            self.pending_mids.remove(&m);
        }
        self.queued_cmds.clear();
    }

    fn execute_delete_book(&mut self, pen_root: PathBuf, book: Book) {
        let m5 = mid5(&book.mid);
        self.worker
            .cancelled_mids
            .lock()
            .unwrap()
            .insert(book.mid.clone());
        // A book that only waited in the queue is free again; one in flight stays "in progress"
        // until its transfer has stopped (TransferDone).
        if self.queued_mids().contains(&m5) {
            self.pending_mids.remove(&m5);
        }
        self.queued_cmds.retain_mut(|(_, cmd)| match cmd {
            Command::InstallFromCatalog { entries, .. } => {
                entries.retain(|e| mid5(&e.mid) != m5);
                !entries.is_empty()
            }
            Command::RunSync { plan, .. } => {
                plan.tess.jobs.retain(|j| {
                    j.tbd_mid.as_deref().map(mid5).as_deref() != Some(m5.as_str())
                        && !j.label.starts_with(&format!("{} ", book.mid))
                });
                plan.kondoo.retain(|(it, _)| mid5(&it.mid) != m5);
                plan.total_jobs() > 0
            }
            _ => true,
        });
        if let Some(p) = &mut self.pen {
            p.books.retain(|b| b.mid != book.mid);
            p.tbd.retain(|m| m != &book.mid);
        }
        if let Some(pl) = &mut self.plan {
            pl.tess.jobs.retain(|j| {
                j.tbd_mid.as_deref() != Some(book.mid.as_str())
                    && !j.label.starts_with(&format!("{} ", book.mid))
            });
            pl.kondoo.retain(|(it, _)| it.mid != book.mid);
        }
        self.confirm_delete_mid = None;
        self.banner = Some((
            true,
            tf!("Deleting {} ({}) and stopping any active transfer…", "Lösche {} ({}) und beende laufende Übertragungen…",
                book.title(),
                book.mid
            ),
            Instant::now(),
        ));
        let _ = self.worker.cmd_tx.send(Command::DeleteBook {
            pen: pen_root,
            book,
        });
    }

    fn poll_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.worker.msg_rx.try_recv() {
            match msg {
                WorkerMsg::BookiiPensListed(list) => {
                    self.bookii_pens = list;
                    self.bookii_polled = true;
                }
                WorkerMsg::PenScanned(res) => {
                    if let Some(note) = crate::pen::Pen::take_repair_note() {
                        self.push_log(LogLevel::Warn, note.clone());
                        self.banner = Some((true, note, Instant::now()));
                    }
                    match res {
                    Ok(Some(snap)) => {
                        let new_root = self.pen.as_ref().map(|p| &p.root) != Some(&snap.root);
                        let root = snap.root.clone();
                        self.pen = Some(snap);
                        self.pen_error = None;
                        self.auto_backup_recordings();
                        if new_root {
                            self.push_log(
                                LogLevel::Info,
                                tf!("Pen connected at {}", "Stift angeschlossen unter {}", root.display()),
                            );
                            if self.cfg.auto_sync_on_connect
                                && self.auto_synced_root.as_ref() != Some(&root)
                            {
                                self.auto_synced_root = Some(root);
                                self.trigger_check_updates(true);
                            } else {
                                self.trigger_check_updates(false);
                            }
                        }
                    }
                    Ok(None) => {
                        if self.pen.is_some() {
                            self.push_log(LogLevel::Warn, "Pen disconnected");
                        }
                        self.pen = None;
                        self.plan = None;
                        self.auto_synced_root = None;
                    }
                    Err(e) => {
                        if self.pen_error.as_ref() != Some(&e) {
                            crate::diag::warn(format!("pen scan: {e}"));
                        }
                        self.pen = None;
                        self.pen_error = Some(e);
                    }
                }
                }
                WorkerMsg::ServerVersions(v) => self.server_versions = v,
                WorkerMsg::RecordingsChanged => {
                    self.rec.reload(&self.cfg);
                    self.rec.auto_running = false;
                    if !self.cfg.recordings_backup_made && !self.rec.entries.is_empty() {
                        self.cfg.recordings_backup_made = true;
                        let _ = self.cfg.save();
                    }
                    self.auto_backup_recordings();
                }
                WorkerMsg::CatalogLoaded(res) => {
                    self.catalog_loading = false;
                    match res {
                        Ok(entries) => {
                            self.push_log(
                                LogLevel::Info,
                                format!("Catalog ready: {} titles", entries.len()),
                            );
                            self.catalog = entries;
                            self.catalog_error = None;
                        }
                        Err(e) => {
                            self.push_log(LogLevel::Error, format!("Catalog failed: {e}"));
                            self.catalog_error = Some(e);
                        }
                    }
                }
                WorkerMsg::PlanReady(res) => {
                    self.plan_loading = false;
                    match res {
                        Ok(plan) => {
                            let n = plan.total_jobs();
                            self.push_log(
                                LogLevel::Info,
                                format!(
                                    "Update check complete: {n} pending ({})",
                                    human(plan.total_bytes())
                                ),
                            );
                            let auto = self.pending_auto_sync;
                            self.pending_auto_sync = false;
                            self.plan = Some(plan);
                            self.plan_error = None;
                            if auto && n > 0 {
                                self.trigger_run_plan();
                            }
                        }
                        Err(e) => {
                            self.pending_auto_sync = false;
                            self.plan_error = Some(e.clone());
                            self.push_log(LogLevel::Error, format!("Update check failed: {e}"));
                        }
                    }
                }
                WorkerMsg::TransferDone(mids) => {
                    for m in mids {
                        self.pending_mids.remove(&m);
                    }
                }
                WorkerMsg::ActionFinished {
                    title,
                    ok,
                    detail,
                    rescan_pen,
                } => {
                    if matches!(title.as_str(), "Pen sync" | "Install") {
                        self.transfers_in_flight = self.transfers_in_flight.saturating_sub(1);
                        if self.transfers_in_flight == 0 && self.queued_cmds.is_empty() {
                            self.pending_mids.clear();
                        }
                    } else if matches!(
                        title.as_str(),
                        "Add music" | "Import book" | "Import files" | "Clean junk"
                    ) {
                        self.pen_jobs_in_flight = self.pen_jobs_in_flight.saturating_sub(1);
                    }
                    self.push_log(
                        if ok { LogLevel::Info } else { LogLevel::Error },
                        format!("{title}: {detail}"),
                    );
                    self.banner = Some((ok, format!("{}: {detail}", task_title(&title)), Instant::now()));
                    self.start_next_queued();
                    if rescan_pen {
                        let _ = self.worker.cmd_tx.send(Command::ScanPen(self.rescan_root()));
                        // Only installs change what the servers have to offer for this pen.
                        let installed = matches!(
                            title.as_str(),
                            "Pen sync" | "Install" | "Import book" | "Import files"
                        );
                        if installed && self.pen.is_some() && !self.has_active_tasks() {
                            self.trigger_check_updates(false);
                        }
                    }
                }
                WorkerMsg::VerifyResults(rows) => {
                    self.push_log(
                        LogLevel::Info,
                        format!("Verified {} Kondoo title(s)", rows.len()),
                    );
                    self.verify_rows = rows;
                }
                WorkerMsg::CoverReady { key, rgba, size } => {
                    self.covers.ready(ctx, key, &rgba, size);
                }
                WorkerMsg::AppUpdateChecked(res) => match res {
                    Ok(info) => {
                        if info.is_newer {
                            self.app_update_status = Some(tf!("Update v{} available (current v{})", "Update v{} verfügbar (installiert v{})",
                                info.latest, info.current
                            ));
                            self.push_log(
                                LogLevel::Info,
                                tf!("App update v{} available", "App-Update v{} verfügbar", info.latest),
                            );
                        } else {
                            self.app_update_status =
                                Some(tf!("Up to date (v{})", "Aktuell (v{})", info.current));
                        }
                        self.app_update = Some(info);
                    }
                    Err(e) => {
                        self.app_update_status = Some(tf!("Check failed: {e}", "Prüfung fehlgeschlagen: {e}"));
                        self.push_log(LogLevel::Warn, format!("App update check failed: {e}"));
                    }
                },
                WorkerMsg::AppUpdateApplied(res) => match res {
                    Ok(path) => {
                        crate::diag::info(format!("updated {}, restarting", path.display()));
                        // Only returns when the new version could not be started.
                        let err = restart_into(&path).err();
                        self.app_updated_path = Some(path.clone());
                        self.banner = Some((
                            err.is_none(),
                            err.unwrap_or_else(|| "Updated. Start Project Otter again to use the new version.".into()),
                            Instant::now(),
                        ));
                    }
                    Err(e) => {
                        self.banner =
                            Some((false, tf!("App update failed: {e}", "App-Update fehlgeschlagen: {e}"), Instant::now()));
                    }
                },
                WorkerMsg::Progress(ev) => self.handle_progress(ev),
                #[cfg(feature = "ble")]
                WorkerMsg::Ble(ev) => match ev {
                    crate::ble::BleEvent::Status(s) => self.ble_status = s,
                    crate::ble::BleEvent::Connected(n) => {
                        self.ble_status = tf!("Connected to {n}", "Verbunden mit {n}");
                        self.push_log(LogLevel::Info, format!("BLE connected: {n}"));
                    }
                    crate::ble::BleEvent::Disconnected => {
                        self.ble_status = if !self.ble_running {
                            "Stopped".into()
                        } else {
                            "Disconnected - scanning...".into()
                        };
                    }
                    crate::ble::BleEvent::Url { url, is_video } => {
                        let tag = if is_video { "Video" } else { "Link" };
                        self.ble_events
                            .push_front((format!("{tag}: {url}"), Some(url), is_video));
                        while self.ble_events.len() > 50 {
                            self.ble_events.pop_back();
                        }
                    }
                    crate::ble::BleEvent::BookMid(m) => {
                        let lbl = self.resolve_mid_label(&m);
                        self.ble_events
                            .push_front((tf!("Tapped {lbl}", "Angetippt: {lbl}"), None, false));
                    }
                    crate::ble::BleEvent::Error(e) => {
                        self.ble_status = tf!("Error: {e}", "Fehler: {e}");
                        self.push_log(LogLevel::Error, format!("BLE: {e}"));
                    }
                },
            }
        }
    }

    fn handle_progress(&mut self, ev: ProgressEvent) {
        let now = Instant::now();
        match ev {
            ProgressEvent::Start {
                id,
                label,
                total,
                phase,
                ..
            } => {
                self.tasks.insert(
                    id,
                    TaskState {
                        label,
                        phase,
                        pos: 0,
                        total,
                        started: now,
                        samples: VecDeque::from([(now, 0)]),
                        finished: None,
                        logged_step: 0,
                    },
                );
                if let Some(t) = self.tasks.get(&id) {
                    crate::diag::info(format!(
                        "task '{}' started ({}, {})",
                        t.label,
                        t.phase.short_label(),
                        human(t.total)
                    ));
                }
            }
            ProgressEvent::Phase { id, phase } => {
                if let Some(t) = self.tasks.get_mut(&id) {
                    if t.phase != phase {
                        let level = if matches!(phase, Phase::Retrying { .. }) { "WARN" } else { "INFO" };
                        crate::diag::log(
                            level,
                            format!("task '{}': {} at {}", t.label, phase.short_label(), human(t.pos)),
                        );
                    }
                    t.phase = phase;
                }
            }
            ProgressEvent::Length { id, total } => {
                if let Some(t) = self.tasks.get_mut(&id) {
                    t.total = total;
                }
            }
            ProgressEvent::Advance { id, delta } => {
                if let Some(t) = self.tasks.get_mut(&id) {
                    t.pos = t.pos.saturating_add(delta);
                    t.samples.push_back((now, t.pos));
                    t.log_progress();
                    while t
                        .samples
                        .front()
                        .map(|(ts, _)| now.duration_since(*ts) > Duration::from_secs(3))
                        .unwrap_or(false)
                    {
                        t.samples.pop_front();
                    }
                }
            }
            ProgressEvent::Position { id, pos } => {
                if let Some(t) = self.tasks.get_mut(&id) {
                    t.pos = pos;
                    t.samples.push_back((now, t.pos));
                    t.log_progress();
                }
            }
            ProgressEvent::Finish { id, ok, message } => {
                if let Some(t) = self.tasks.get_mut(&id) {
                    if ok && t.total > 0 {
                        t.pos = t.total;
                    }
                    let elapsed = now.duration_since(t.started);
                    crate::diag::log(
                        if ok { "INFO" } else { "ERROR" },
                        format!(
                            "task '{}' {} after {:.1}s at {} / {}: {message}",
                            t.label,
                            if ok { "finished" } else { "FAILED" },
                            elapsed.as_secs_f32(),
                            human(t.pos),
                            human(t.total)
                        ),
                    );
                    t.phase = if ok {
                        Phase::Done
                    } else {
                        Phase::Failed(message.clone())
                    };
                    if !ok && !message.to_lowercase().contains("cancel") {
                        let what = format!("{}: {message}", t.label);
                        self.report.unreported.push(what.clone());
                        if self.report.want_capture.is_none() {
                            self.report.want_capture = Some(CaptureFor::Auto(what));
                        }
                    }
                    t.finished = Some((ok, message, elapsed));
                }
                while self.tasks.len() > 60 {
                    let first_done = self
                        .tasks
                        .iter()
                        .find(|(_, t)| t.finished.is_some())
                        .map(|(k, _)| *k);
                    if let Some(k) = first_done {
                        self.tasks.remove(&k);
                    } else {
                        break;
                    }
                }
            }
            ProgressEvent::Log { level, message } => self.push_log(level, message),
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        if self.tiptoi_mode {
            let mut gmes = Vec::new();
            let mut wrong = false;
            for p in dropped {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                if ext == "gme" {
                    gmes.push(p);
                } else if matches!(ext.as_str(), "kii" | "zip" | "mp3" | "wav") {
                    wrong = true;
                }
            }
            if !gmes.is_empty() {
                self.tip.import_files(gmes);
            } else if wrong {
                self.tip.banner = Some((
                    false,
                    "tiptoi mode uses .gme titles; switch to BOOKii mode for .kii/.zip books or music.".into(),
                    Instant::now(),
                ));
            }
            return;
        }
        let Some(pen) = &self.pen else {
            self.banner = Some((
                false,
                "Connect a pen before dropping files.".into(),
                Instant::now(),
            ));
            return;
        };
        let mut music = vec![];
        let mut books = vec![];
        let mut saw_gme = false;
        for p in dropped {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            match ext.as_str() {
                "mp3" | "wav" => music.push(p),
                "kii" | "zip" | "png" | "txt" => books.push(p),
                "gme" => saw_gme = true,
                _ => {}
            }
        }
        if saw_gme && music.is_empty() && books.is_empty() {
            self.banner = Some((
                false,
                "BOOKii mode uses .kii/.zip books; switch to tiptoi mode for .gme titles.".into(),
                Instant::now(),
            ));
            return;
        }
        if !music.is_empty() && !books.is_empty() {
            let n = music.len() + books.len();
            self.dispatch_pen_job(
                tf!("Import {n} dropped file(s)", "{n} abgelegte Datei(en) importieren"),
                Command::ImportDropped {
                    pen: pen.root.clone(),
                    music,
                    books,
                },
            );
        } else if !music.is_empty() {
            let n = music.len();
            self.dispatch_pen_job(
                tf!("Add {n} track(s)", "{n} Musiktitel hinzufügen"),
                Command::AddMusic {
                    pen: pen.root.clone(),
                    files: music,
                },
            );
        } else if !books.is_empty() {
            let n = books.len();
            self.dispatch_pen_job(
                tf!("Import {n} book file(s)", "{n} Buchdatei(en) importieren"),
                Command::ImportLocalBooks {
                    pen: pen.root.clone(),
                    files: books,
                },
            );
        }
    }
}

impl eframe::App for OtterApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let p = apply_theme(ctx, self.dark_mode);
        self.poll_messages(ctx);
        self.handle_screenshots(ctx);
        if !self.has_active_tasks()
            && !self.tip.has_active_job()
            && let Some(info) = self.app_update_pending.take()
        {
            let _ = self.worker.cmd_tx.send(Command::ApplyAppUpdate { info });
        }
        self.handle_dropped_files(ctx);

        if self.has_active_tasks() || self.plan_loading || self.catalog_loading {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
        let idle = !self.has_active_tasks() && !self.tip.has_active_job();
        if idle && self.last_pen_poll.elapsed() >= Duration::from_secs(2) {
            self.last_pen_poll = Instant::now();
            if self.pen_override.is_none() {
                let _ = self.worker.cmd_tx.send(Command::PollPen {
                    current_root: self.pen.as_ref().map(|s| s.root.clone()),
                });
            }
        }
        self.tip.tick(ctx, false);

        // Hot-swap detection across both BOOKii and tiptoi pens (ideal for single-cable swaps).
        let curr_b: HashSet<PathBuf> = self.bookii_pens.iter().map(|b| b.root.clone()).collect();
        let curr_t: HashSet<PathBuf> = self.tip.pens.iter().map(|t| t.root.clone()).collect();
        if idle {
            let new_t = self.prev_tiptoi_roots.as_ref().and_then(|prev| {
                self.tip.pens.iter().find(|t| !prev.contains(&t.root)).map(|t| t.key())
            });
            let new_b = self
                .prev_bookii_roots
                .as_ref()
                .and_then(|prev| curr_b.iter().find(|r| !prev.contains(*r)).cloned());
            if let Some(k) = new_t {
                self.tip.select_key(k);
                self.set_tiptoi_mode(true);
            } else if let Some(r) = new_b {
                let _ = self.worker.cmd_tx.send(Command::ScanPen(Some(r)));
                self.set_tiptoi_mode(false);
            }
        }
        if self.bookii_polled || self.pen_override.is_some() {
            self.prev_bookii_roots = Some(curr_b);
        }
        if self.tip.polled {
            self.prev_tiptoi_roots = Some(curr_t);
        }

        if self.tiptoi_mode {
            let sel = self.tip.pen().map(|p| p.log.serial.clone()).filter(|s| !s.is_empty());
            if (sel.is_some() && sel != self.cfg.tiptoi_pen)
                || self.cfg.tiptoi_backup_dir.as_ref() != Some(&self.tip.backup_dir)
            {
                if sel.is_some() {
                    self.cfg.tiptoi_pen = sel;
                }
                self.cfg.tiptoi_backup_dir = Some(self.tip.backup_dir.clone());
                let _ = self.cfg.save();
            }
        }

        // Left navigation rail.
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .exact_width(256.0)
            .frame(
                egui::Frame::NONE
                    .fill(p.rail)
                    .stroke(egui::Stroke::new(1.0_f32, p.border))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                self.render_sidebar(ui, &p);
            });

        // One transfer dock for both stores, so switching never hides a running transfer.
        let active_ids: Vec<TaskId> = self
            .tasks
            .iter()
            .filter(|(_, t)| t.finished.is_none())
            .map(|(k, _)| *k)
            .collect();
        if !active_ids.is_empty() || self.tip.has_active_job() {
            egui::TopBottomPanel::bottom("transfer_dock")
                .frame(
                    egui::Frame::NONE
                        .fill(p.surface)
                        .stroke(egui::Stroke::new(1.0_f32, p.border))
                        .inner_margin(egui::Margin::symmetric(18, 12)),
                )
                .show(ctx, |ui| {
                    if !active_ids.is_empty() {
                        self.render_transfer_dock(ui, &p, &active_ids);
                    }
                    self.tip.job_bar(ui, &p);
                });
        }

        // Main content area.
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(p.bg)
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ctx, |ui| {
                self.render_top_strip(ui, &p);
                if self.tiptoi_mode {
                    self.tip.grid_view = self.grid_view;
                    self.tip.ui(ui, &p, &mut self.covers);
                    self.grid_view = self.tip.grid_view;
                    return;
                }
                if let Some((ok, msg, at)) = &self.banner.clone()
                    && at.elapsed() < Duration::from_secs(10)
                {
                    let (fg, bg) = if *ok {
                        (p.success, p.success_soft)
                    } else {
                        (p.danger, p.danger_soft)
                    };
                    egui::Frame::NONE
                        .fill(bg)
                        .stroke(egui::Stroke::new(1.0_f32, fg.linear_multiply(0.5)))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(msg).color(fg).strong())
                                        .wrap(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button(t("Dismiss", "Ausblenden")).clicked() {
                                            self.banner = None;
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(10.0);
                }

                match self.tab {
                    Tab::OnPen => self.render_on_pen(ui, &p),
                    Tab::Catalog => self.render_catalog(ui, &p),
                    Tab::Transfers => self.render_transfers(ui, &p),
                    Tab::Music => self.render_music(ui, &p),
                    Tab::Device => self.render_device(ui, &p),
                }
            });

        self.render_report_window(ctx, &p);

        // Drag-and-drop hover overlay.
        if !ctx.input(|i| i.raw.hovered_files.is_empty()) {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                egui::Color32::from_rgba_unmultiplied(10, 14, 22, 190),
            );
            let drop_text = if self.tiptoi_mode {
                "Drop .gme titles to install onto the tiptoi pen"
            } else {
                "Drop .kii / .zip books or .mp3 / .wav music to copy to pen"
            };
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                drop_text,
                egui::FontId::proportional(20.0),
                p.accent,
            );
        }
    }
}

impl OtterApp {
    /// Requests a screenshot when a report needs one, and turns the reply into
    /// a report (saved locally, and filed on its own when auto-report is on).
    fn handle_screenshots(&mut self, ctx: &egui::Context) {
        if self.report.want_capture.is_some() && !self.report.capture_requested {
            self.report.capture_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let Some(image) = shot else {
            return;
        };
        let Some(purpose) = self.report.want_capture.take() else {
            return;
        };
        self.report.capture_requested = false;
        let png = crate::report::encode_png(
            image.as_raw(),
            image.size[0] as u32,
            image.size[1] as u32,
        );
        match purpose {
            CaptureFor::Manual => {
                self.report.screenshot = png;
                self.report.shot_tex = None;
                self.report.title = self.default_report_title();
                self.report.preview = self.build_report(&self.report.note.clone());
                self.report.saved_dir = None;
                self.report.status = None;
                self.report.window_open = true;
            }
            CaptureFor::Auto(what) => {
                let body = self.build_report("");
                let dir = crate::report::save(&body, png.as_deref()).ok();
                if let Some(d) = &dir {
                    self.push_log(
                        LogLevel::Warn,
                        tf!("Problem report saved to {} (warning sign, top right, to send it)", "Problembericht gespeichert unter {} (zum Senden: Warnzeichen oben rechts)",
                            d.display()
                        ),
                    );
                }
                let report = crate::report::Report {
                    title: report_title(&what),
                    markdown: body,
                    log: crate::report::log_attachment(),
                    screenshot_png: png,
                    manual: false,
                };
                match self.cfg.error_reports {
                    Some(true) => {
                        if self.report.auto_sent.insert(what.clone()) {
                            self.send_report(report);
                        }
                    }
                    // Ask once; the answer is kept in the config.
                    None => self.report.pending = Some(report),
                    Some(false) => {}
                }
            }
        }
    }

    fn send_report(&mut self, report: crate::report::Report) {
        let manual = report.manual;
        match crate::report::send(report) {
            Some(id) => {
                self.report.unreported.clear();
                if manual {
                    // Close the report window and bow.
                    self.report.window_open = false;
                    self.report.note.clear();
                    self.report.thanks = Some(Instant::now());
                }
                self.push_log(
                    LogLevel::Info,
                    tf!("Error report sent to the developer (ID {})", "Fehlerbericht an den Entwickler gesendet (ID {})", &id[..8.min(id.len())]),
                );
                self.report.status = Some((true, tf!("Sent. Report ID: {id}", "Gesendet. Bericht-ID: {id}")));
            }
            None if manual => {
                self.report.status = Some((false, t("Not sent: error reporting is turned off in this build.", "Nicht gesendet: Fehlerberichte sind in dieser Version abgeschaltet.").into()));
            }
            None => {}
        }
    }

    fn set_error_reports(&mut self, on: bool) {
        self.cfg.error_reports = Some(on);
        crate::report::set_consent(on);
        let _ = self.cfg.save();
        crate::diag::info(format!("automatic error reports {}", if on { "enabled" } else { "disabled" }));
    }

    fn default_report_title(&self) -> String {
        match self.report.unreported.last() {
            Some(e) => report_title(e),
            None => "Problem report".into(),
        }
    }

    /// Markdown snapshot of what the app shows and did: system, pen, transfer
    /// queue, recent log and (Linux) kernel USB/storage messages. Home paths
    /// and the user name are removed.
    fn build_report(&self, note: &str) -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        let _ = writeln!(s, "## What happened");
        let note = note.trim();
        let _ = writeln!(
            s,
            "{}\n",
            if note.is_empty() { "(no description given)" } else { note }
        );
        if !self.report.unreported.is_empty() {
            let _ = writeln!(s, "**Errors:**");
            for e in self.report.unreported.iter().rev().take(10) {
                let _ = writeln!(s, "- `{e}`");
            }
            let _ = writeln!(s);
        }
        let _ = writeln!(s, "## System\n{}", crate::report::system_info());
        let tab = match self.tab {
            Tab::OnPen => "On Pen",
            Tab::Catalog => "All Catalogs",
            Tab::Transfers => "Transfers",
            Tab::Music => "Music & Audio",
            Tab::Device => "Device & Updates",
        };
        let _ = writeln!(s, "- Screen: {tab}\n");
        let _ = writeln!(s, "## Pen");
        match &self.pen {
            Some(pen) => {
                let _ = writeln!(s, "- Mounted at: `{}`", pen.root.display());
                let _ = writeln!(
                    s,
                    "- Firmware {} / image {} (server: {:?} / {:?})",
                    pen.settings.int("firmwareVersion").unwrap_or(0),
                    pen.settings.int("ImageVersion").unwrap_or(0),
                    self.server_versions.firmware,
                    self.server_versions.image
                );
                if let Some((total, free)) = pen.space {
                    let _ = writeln!(s, "- Storage: {} free of {}", human(free), human(total));
                }
                let _ = writeln!(
                    s,
                    "- Books: {}, requested (TBD): {}, music files: {}\n",
                    pen.books.len(),
                    pen.tbd.len(),
                    pen.music.len()
                );
            }
            None => {
                let _ = writeln!(
                    s,
                    "- Not connected{}\n",
                    self.pen_error
                        .as_ref()
                        .map(|e| format!(" ({e})"))
                        .unwrap_or_default()
                );
            }
        }
        let _ = writeln!(s, "## App state");
        let _ = writeln!(
            s,
            "- Settings: connections {}, parallel {}, keep cache {}, software updates {}, Kondoo {}, auto-sync {}, auto reports {}",
            self.cfg.connections,
            self.cfg.parallel,
            self.cfg.keep_cache,
            self.cfg.include_software_updates,
            self.cfg.include_kondoo,
            self.cfg.auto_sync_on_connect,
            match self.cfg.error_reports {
                Some(true) => "on",
                Some(false) => "off",
                None => "not asked yet",
            }
        );
        let _ = writeln!(
            s,
            "- Pen source: {}",
            match &self.pen_override {
                Some(p) => format!("folder chosen by hand: `{}`", p.display()),
                None => "auto-detect".into(),
            }
        );
        let _ = writeln!(
            s,
            "- Catalog: {} entries{}{}",
            self.catalog.len(),
            if self.catalog_loading { ", loading" } else { "" },
            self.catalog_error.as_ref().map(|e| format!(", error: {e}")).unwrap_or_default()
        );
        let plan = self.plan_summary_lines();
        let _ = writeln!(
            s,
            "- Update check: {}{}",
            if self.plan_loading {
                "running".to_string()
            } else if plan.is_empty() {
                "nothing pending".to_string()
            } else {
                plan.join("; ")
            },
            self.plan_error.as_ref().map(|e| format!(", error: {e}")).unwrap_or_default()
        );
        if let Some((ok, msg, at)) = &self.banner {
            let _ = writeln!(
                s,
                "- Banner ({}, {}s ago): {msg}",
                if *ok { "ok" } else { "error" },
                at.elapsed().as_secs()
            );
        }
        if let Some(st) = &self.app_update_status {
            let _ = writeln!(s, "- App update: {st}");
        }
        #[cfg(feature = "ble")]
        let _ = writeln!(s, "- Bluetooth: {}", self.ble_status);
        let _ = writeln!(s);
        let _ = writeln!(s, "## Transfer queue");
        if self.tasks.is_empty() {
            let _ = writeln!(s, "(empty)");
        }
        for t in self.tasks.values() {
            let (state, detail) = match &t.finished {
                Some((true, m, d)) => ("done".to_string(), format!("{m} ({:.1}s)", d.as_secs_f32())),
                Some((false, m, d)) => ("FAILED".to_string(), format!("{m} ({:.1}s)", d.as_secs_f32())),
                None => (t.phase.short_label(), String::new()),
            };
            let _ = writeln!(
                s,
                "- {} [{}] {} / {} {}",
                t.label,
                state,
                human(t.pos),
                human(t.total),
                detail
            );
        }
        let _ = writeln!(s);
        let logs: Vec<String> = self
            .logs
            .iter()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|l| format!("[{}] {:?} {}", l.time, l.level, l.text))
            .collect();
        let _ = writeln!(
            s,
            "<details><summary>Activity log as shown (last {} lines)</summary>\n\n```\n{}\n```\n</details>\n",
            logs.len(),
            logs.join("\n")
        );
        if let Some(k) = crate::report::kernel_log() {
            let _ = writeln!(
                s,
                "<details><summary>Kernel log (USB / storage, last hour)</summary>\n\n```\n{k}\n```\n</details>\n"
            );
        }
        // The debug log travels as an attachment (see report::file_issue). The
        // body itself stays well under GitHub's 65,536-character cap.
        const BODY_LIMIT: usize = 30_000;
        let mut s = crate::report::redact(&s);
        if s.len() > BODY_LIMIT {
            let mut cut = BODY_LIMIT;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            s.truncate(cut);
            s.push_str("\n…(cut)\n```\n</details>\n");
        }
        s
    }

    /// The slim row above every tab, with the report button at the right.
    fn render_top_strip(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let n = self.report.unreported.len();
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (color, tip) = if n > 0 {
                    (p.danger, format!("{n} problem(s) since the last report: click to report"))
                } else {
                    (p.muted, "Report a problem".to_string())
                };
                let size = egui::vec2(if n > 0 { 52.0 } else { 30.0 }, 26.0);
                let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                let resp = resp.on_hover_text(tip);
                let painter = ui.painter();
                if resp.hovered() {
                    painter.rect_filled(rect, 6.0, p.surface_alt);
                }
                let c = egui::pos2(rect.left() + 15.0, rect.center().y);
                let tri = vec![
                    egui::pos2(c.x, c.y - 9.0),
                    egui::pos2(c.x + 10.0, c.y + 8.0),
                    egui::pos2(c.x - 10.0, c.y + 8.0),
                ];
                painter.add(egui::Shape::convex_polygon(
                    tri,
                    if n > 0 { color } else { egui::Color32::TRANSPARENT },
                    egui::Stroke::new(1.8_f32, color),
                ));
                painter.text(
                    egui::pos2(c.x, c.y + 2.0),
                    egui::Align2::CENTER_CENTER,
                    "!",
                    egui::FontId::proportional(13.0),
                    if n > 0 { p.bg } else { color },
                );
                if n > 0 {
                    painter.text(
                        egui::pos2(rect.right() - 12.0, rect.center().y),
                        egui::Align2::CENTER_CENTER,
                        n.to_string(),
                        egui::FontId::proportional(13.0),
                        color,
                    );
                }
                if resp.clicked() && self.report.want_capture.is_none() {
                    self.report.want_capture = Some(CaptureFor::Manual);
                }
            });
        });
        ui.add_space(4.0);
    }

    /// The one-time question after the first failure: send reports on their own?
    fn render_consent_prompt(&mut self, ctx: &egui::Context, p: &Palette) {
        if self.report.pending.is_none() || self.cfg.error_reports.is_some() {
            return;
        }
        egui::Window::new(t("Send error reports?", "Fehlerberichte senden?"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(460.0)
            .show(ctx, |ui| {
                ui.label(t("Something went wrong. Should Otter send error reports to the developer automatically, now and in future?", "Etwas ist schiefgegangen. Soll Otter Fehlerberichte jetzt und künftig automatisch an den Entwickler senden?"));
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "A report holds the error, what Otter showed and did (app state, transfer queue, \
                         debug log, kernel USB messages) and a screenshot of the Otter window. Your home \
                         folder and user name are removed. Reports go to Sentry (EU, Germany) and are only \
                         used to fix bugs. You can change this any time under Device & Updates.",
                    )
                    .size(11.5)
                    .color(p.muted),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button(p, t("Yes, send reports", "Ja, Berichte senden"))).clicked() {
                        self.set_error_reports(true);
                        if let Some(r) = self.report.pending.take() {
                            self.send_report(r);
                            self.report.thanks = Some(Instant::now());
                        }
                    }
                    if ui.button(t("No, thanks", "Nein, danke")).clicked() {
                        self.set_error_reports(false);
                        self.report.pending = None;
                    }
                });
            });
    }

    /// "Thank you for your report" with the bowing otter, for a few seconds.
    fn render_thanks(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(since) = self.report.thanks else { return };
        if since.elapsed() > Duration::from_secs(6) {
            self.report.thanks = None;
            return;
        }
        let tex = self.report.thanks_tex.get_or_insert_with(|| {
            let img = image::load_from_memory(OTTER_THANKS_PNG)
                .map(|i| i.to_rgba8())
                .unwrap_or_default();
            let size = [img.width() as usize, img.height() as usize];
            ctx.load_texture(
                "otter-thanks",
                egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                egui::TextureOptions::LINEAR,
            )
        });
        let tex_id = tex.id();
        let mut close = false;
        egui::Window::new("thanks")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(p.surface)
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((tex_id, egui::vec2(160.0, 160.0))).corner_radius(16.0));
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(t("Thank you for your report!", "Danke für deinen Bericht!")).size(18.0).strong());
                    ui.label(
                        egui::RichText::new(t("It helps make Otter better.", "Er hilft, Otter besser zu machen."))
                            .size(12.0)
                            .color(p.muted),
                    );
                    ui.add_space(8.0);
                    if ui.button(t("Close", "Schließen")).clicked() {
                        close = true;
                    }
                });
            });
        if close {
            self.report.thanks = None;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn render_report_window(&mut self, ctx: &egui::Context, p: &Palette) {
        self.render_consent_prompt(ctx, p);
        self.render_thanks(ctx, p);
        if !self.report.window_open {
            return;
        }
        let mut open = true;
        egui::Window::new(t("Report a problem", "Problem melden"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([640.0, 560.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(t("Title", "Titel"));
                ui.add(egui::TextEdit::singleline(&mut self.report.title).desired_width(f32::INFINITY));
                ui.add_space(4.0);
                ui.label(t("What happened? (optional)", "Was ist passiert? (optional)"));
                if ui
                    .add(
                        egui::TextEdit::multiline(&mut self.report.note)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    )
                    .changed()
                {
                    self.report.preview = self.build_report(&self.report.note.clone());
                }
                ui.add_space(4.0);
                // What goes along: the screenshot (shown small), the debug log and report.md.
                if self.report.shot_tex.is_none()
                    && let Some(img) = self
                        .report
                        .screenshot
                        .as_deref()
                        .and_then(|b| image::load_from_memory(b).ok())
                {
                    let img = img.thumbnail(320, 200).to_rgba8();
                    let size = [img.width() as usize, img.height() as usize];
                    self.report.shot_tex = Some(ui.ctx().load_texture(
                        "report-shot",
                        egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                        egui::TextureOptions::LINEAR,
                    ));
                }
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.report.shot_tex {
                        ui.add(egui::Image::new((tex.id(), tex.size_vec2())).corner_radius(6.0))
                            .on_hover_text(t("screenshot.png: the Otter window when you opened this report", "screenshot.png: das Otter-Fenster beim Öffnen dieses Berichts"));
                    }
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(t("Attached", "Angehängt")).strong());
                        ui.label(if self.report.screenshot.is_some() {
                            "✔ screenshot.png"
                        } else {
                            "✘ no screenshot (could not capture the window)"
                        });
                        ui.label("✔ otter.log (debug log)");
                        ui.label("✔ report.md (below)");
                        ui.label(
                            egui::RichText::new(t("Home folder and user name are removed.", "Persönlicher Ordner und Benutzername werden entfernt."))
                                .size(11.5)
                                .color(p.muted),
                        );
                    });
                });
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.report.preview.as_str())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    );
                });
                ui.add_space(6.0);
                let mut auto = self.cfg.error_reports == Some(true);
                if ui
                    .checkbox(&mut auto, t("Send error reports automatically when something fails", "Fehlerberichte bei Problemen automatisch senden"))
                    .changed()
                {
                    self.set_error_reports(auto);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let body = self.report.preview.clone();
                    // Without an error, name it after the user's words, not "Problem report".
                    let note = self.report.note.trim();
                    let title = if self.report.title == "Problem report" && !note.is_empty() {
                        let first = note.lines().next().unwrap_or(note);
                        let mut t: String = first.chars().take(80).collect();
                        if first.chars().count() > 80 {
                            t.push('…');
                        }
                        format!("Feedback: {t}")
                    } else {
                        self.report.title.clone()
                    };
                    if ui
                        .add(primary_button(p, t("Send report", "Bericht senden")))
                        .on_hover_text(t("Sends this report with its attachments to the developer (Sentry, EU)", "Sendet diesen Bericht mit Anhängen an den Entwickler (Sentry, EU)"))
                        .clicked()
                    {
                        self.report.saved_dir = crate::report::save(&body, self.report.screenshot.as_deref()).ok();
                        self.send_report(crate::report::Report {
                            title,
                            markdown: body.clone(),
                            log: crate::report::log_attachment(),
                            screenshot_png: self.report.screenshot.clone(),
                            manual: true,
                        });
                    }
                    if ui.button(t("Save & open folder", "Speichern & Ordner öffnen")).clicked() {
                        match crate::report::save(&body, self.report.screenshot.as_deref()) {
                            Ok(d) => {
                                crate::report::open(&d.display().to_string());
                                self.report.status = Some((true, tf!("Saved to {}", "Gespeichert unter {}", d.display())));
                                self.report.saved_dir = Some(d);
                            }
                            Err(e) => self.report.status = Some((false, format!("{e:#}"))),
                        }
                    }
                    if ui.button(t("Copy", "Kopieren")).clicked() {
                        ui.ctx().copy_text(format!("# {}\n\n{body}", self.report.title));
                    }
                    if ui.button(t("Clear errors", "Fehler zurücksetzen")).on_hover_text(t("Reset the warning sign without reporting", "Warnzeichen zurücksetzen, ohne zu melden")).clicked() {
                        self.report.unreported.clear();
                    }
                });
                if let Some((ok, msg)) = &self.report.status {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(msg).size(11.5).color(if *ok { p.success } else { p.danger }),
                        )
                        .wrap(),
                    );
                }
            });
        if !open {
            self.report.window_open = false;
        }
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            if let Some(tex) = &self.logo_tex {
                ui.add(
                    egui::Image::new(tex)
                        .fit_to_exact_size(egui::vec2(40.0, 40.0))
                        .corner_radius(8.0),
                );
            }
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Project Otter")
                        .size(17.5)
                        .strong()
                        .color(p.text),
                );
                ui.label(
                    egui::RichText::new(format!("v{APP_VERSION}"))
                        .size(11.5)
                        .color(p.muted),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let lbl = if self.dark_mode { t("Light", "Hell") } else { t("Dark", "Dunkel") };
                if ui
                    .small_button(lbl)
                    .on_hover_text(t("Toggle Dark / Light theme", "Zwischen hell und dunkel wechseln"))
                    .clicked()
                {
                    self.dark_mode = !self.dark_mode;
                }
            });
        });

        ui.add_space(12.0);
        self.store_switch(ui, p);
        self.connected_pens_panel(ui, p);
        ui.add_space(10.0);
        if self.tiptoi_mode {
            self.tip.sidebar(ui, p);
            return;
        }

        let book_badge = self.pen.as_ref().map(|s| s.books.len().to_string());
        let cat_badge = if self.catalog.is_empty() {
            None
        } else {
            Some(self.catalog.len().to_string())
        };
        let kondoo_count = self.catalog.iter().filter(|e| e.kondoo.is_some()).count();
        let kondoo_badge = if kondoo_count == 0 {
            None
        } else {
            Some(kondoo_count.to_string())
        };
        let active_n = self.tasks.values().filter(|t| t.finished.is_none()).count();
        let pending_n = self.plan.as_ref().map(|pl| pl.total_jobs()).unwrap_or(0);
        let pending_bytes = self.plan.as_ref().map(|pl| pl.total_bytes()).unwrap_or(0);
        let transfer_badge = if active_n > 0 {
            Some(format!("{active_n} live"))
        } else if pending_n > 0 {
            Some(format!("{pending_n} pending"))
        } else {
            None
        };
        let audio_badge = self
            .pen
            .as_ref()
            .map(|s| (s.music.len() + s.recordings.len()).to_string())
            .filter(|v| v != "0");
        let upd_badge = self
            .app_update
            .as_ref()
            .filter(|u| u.is_newer)
            .map(|u| format!("v{}", u.latest));

        self.nav_item(ui, p, Tab::OnPen, t("On Pen", "Auf dem Stift"), book_badge.as_deref(), false);
        self.nav_item(
            ui,
            p,
            Tab::Catalog,
            t("All Catalogs", "Alle Kataloge"),
            cat_badge.as_deref(),
            false,
        );

        // Quick-jump shortcut straight to Kondoo Verlag catalog.
        let kondoo_selected =
            self.tab == Tab::Catalog && self.cat_show_kondoo && !self.cat_show_tessloff;
        let k_fill = if kondoo_selected {
            p.kondoo_soft
        } else {
            egui::Color32::TRANSPARENT
        };
        let k_stroke = if kondoo_selected {
            egui::Stroke::new(1.0_f32, p.kondoo.linear_multiply(0.6))
        } else {
            egui::Stroke::NONE
        };
        let k_resp = egui::Frame::NONE
            .fill(k_fill)
            .stroke(k_stroke)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("  Kondoo Verlag")
                            .color(if kondoo_selected { p.kondoo } else { p.muted })
                            .size(13.0)
                            .strong(),
                    );
                    if let Some(b) = &kondoo_badge {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            pill(ui, b, p.kondoo, p.kondoo_soft);
                        });
                    }
                });
            })
            .response
            .interact(egui::Sense::click());
        if k_resp.clicked() {
            self.tab = Tab::Catalog;
            self.cat_show_kondoo = true;
            self.cat_show_tessloff = false;
            self.cat_publisher = "All".into();
        }

        self.nav_item(
            ui,
            p,
            Tab::Transfers,
            t("Transfers", "Übertragungen"),
            transfer_badge.as_deref(),
            active_n > 0 || pending_n > 0,
        );
        self.nav_item(
            ui,
            p,
            Tab::Music,
            t("Music & Audio", "Musik & Audio"),
            audio_badge.as_deref(),
            false,
        );
        self.nav_item(
            ui,
            p,
            Tab::Device,
            t("Device & Updates", "Gerät & Updates"),
            upd_badge.as_deref(),
            upd_badge.is_some(),
        );

        // Bottom-pinned pen card, rendered strictly top-down inside!
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            card_frame(p).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(pen) = &self.pen.clone() {
                        ui.horizontal(|ui| {
                            pill(ui, t("CONNECTED", "VERBUNDEN"), p.success, p.success_soft);
                            if crate::pen::Pen::writing() {
                                pill(ui, t("Writing, don't unplug", "Schreibt – nicht abziehen"), p.danger, p.danger_soft);
                            } else if crate::pen::Pen::mounted_read_only(&pen.root) == Some(true) {
                                pill(ui, t("Safe to unplug", "Kann abgezogen werden"), p.success, p.success_soft);
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button(t("Rescan", "Neu suchen")).clicked() {
                                    let _ = self.worker.cmd_tx.send(Command::ScanPen(self.rescan_root()));
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(pen.root.display().to_string())
                                    .size(11.0)
                                    .color(p.muted)
                                    .monospace(),
                            )
                            .truncate(),
                        );
                        if let Some((total, free)) = pen.space {
                            let used = total.saturating_sub(free);
                            let frac = if total > 0 { used as f32 / total as f32 } else { 0.0 };
                            ui.add_space(6.0);
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_height(6.0)
                                    .fill(if frac > 0.9 { p.warn } else { p.accent }),
                            );
                            ui.label(
                                egui::RichText::new(tf!("{} free of {}", "{} frei von {}", human(free), human(total)))
                                    .size(11.0)
                                    .color(p.muted),
                            );
                        }
                        let fw = pen.settings.int("firmwareVersion").unwrap_or(0);
                        let iso = pen.settings.int("ImageVersion").unwrap_or(0);
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let fw_new = self.server_versions.firmware.map(|r| r > fw).unwrap_or(false);
                            let iso_new = self.server_versions.image.map(|r| r > iso).unwrap_or(false);
                            pill(
                                ui,
                                &format!("FW v{fw}"),
                                if fw_new { p.warn } else { p.muted },
                                if fw_new { p.warn_soft } else { p.surface_alt },
                            );
                            pill(
                                ui,
                                &format!("ISO v{iso}"),
                                if iso_new { p.warn } else { p.muted },
                                if iso_new { p.warn_soft } else { p.surface_alt },
                            );
                        });
                        self.render_recordings_notice(ui, p);
                        ui.add_space(8.0);
                        let summary_lines = self.plan_summary_lines();
                        if pending_n > 0 {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "{pending_n} pending ({}):",
                                        human(pending_bytes)
                                    ))
                                    .size(11.0)
                                    .color(p.accent)
                                    .strong(),
                                )
                                .wrap(),
                            );
                            for line in summary_lines.iter().take(2) {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(format!("- {line}")).size(10.5).color(p.muted))
                                        .truncate(),
                                );
                            }
                            if summary_lines.len() > 2 {
                                ui.label(
                                    egui::RichText::new(format!("  +{} more (see Transfers)", summary_lines.len() - 2))
                                        .size(10.5)
                                        .color(p.muted),
                                );
                            }
                            ui.add_space(4.0);
                        }
                        let btn_label = if pending_n > 0 {
                            tf!("Review {pending_n} Pending", "{pending_n} offene ansehen")
                        } else if self.plan_loading {
                            "Checking updates...".into()
                        } else {
                            "Check for Updates".into()
                        };
                        let resp = ui
                            .add_enabled(
                                !self.has_active_tasks() && !self.plan_loading,
                                primary_button(p, &btn_label).min_size(egui::vec2(ui.available_width(), 32.0)),
                            )
                            .on_hover_text(if summary_lines.is_empty() {
                                "Check Tessloff & Kondoo servers for missing or updated books and firmware".into()
                            } else {
                                summary_lines.join("\n")
                            });
                        if resp.clicked() {
                            if pending_n > 0 {
                                self.tab = Tab::Transfers;
                            } else {
                                self.trigger_check_updates(false);
                            }
                        }
                    } else {
                        pill(ui, t("NO PEN", "KEIN STIFT"), p.warn, p.warn_soft);
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(t("Plug in your pen via USB or choose a mount folder.", "Stift per USB anschließen oder Ordner wählen."))
                                    .size(11.5)
                                    .color(p.muted),
                            )
                            .wrap(),
                        );
                        if let Some(err) = &self.pen_error {
                            ui.add(egui::Label::new(egui::RichText::new(err).size(11.0).color(p.danger)).wrap());
                        }
                        ui.add_space(6.0);
                        if ui
                            .add(primary_button(p, t("Search again", "Erneut suchen")).min_size(egui::vec2(ui.available_width(), 28.0)))
                            .on_hover_text(t("Look for the pen again and retry mounting it. Replugging is also picked up automatically.", "Stift erneut suchen und einhängen. Neu einstecken wird auch von selbst erkannt."))
                            .clicked()
                        {
                            self.pen_override = None;
                            self.pen_error = None;
                            let _ = self.worker.cmd_tx.send(Command::RetryPen);
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.small_button(t("Folder...", "Ordner…")).clicked()
                            && let Some(dir) = rfd::FileDialog::new().pick_folder()
                        {
                            self.pen_override = Some(dir.clone());
                            let _ = self.worker.cmd_tx.send(Command::ScanPen(Some(dir)));
                        }
                        if self.pen_override.is_some() && ui.small_button(t("Auto", "Automatisch")).clicked() {
                            self.pen_override = None;
                            let _ = self.worker.cmd_tx.send(Command::ScanPen(None));
                        }
                    });
                });
            });
        });
    }

    fn set_tiptoi_mode(&mut self, on: bool) {
        if self.tiptoi_mode != on {
            self.tiptoi_mode = on;
            self.cfg.store = if on { "tiptoi" } else { "bookii" }.into();
            let _ = self.cfg.save();
        }
    }

    /// Switches between the BOOKii store (Tessloff, Kondoo) and the tiptoi store; each shows only
    /// its own pens and books.
    fn store_switch(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let mut next = self.tiptoi_mode;
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 8.0) / 2.0;
            for (is_tip, label) in [(false, "BOOKii"), (true, "tiptoi")] {
                let sel = self.tiptoi_mode == is_tip;
                let b = egui::Button::new(
                    egui::RichText::new(label).strong().color(if sel { p.accent } else { p.muted }),
                )
                .fill(if sel { p.accent_soft } else { p.surface })
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if sel { p.accent.linear_multiply(0.6) } else { p.border },
                ))
                .min_size(egui::vec2(w, 30.0));
                if ui.add(b).clicked() {
                    next = is_tip;
                }
            }
        });
        let store_sub = if next {
            t("Store: tiptoi audio files", "Bereich: tiptoi-Audiodateien")
        } else {
            t("Store: Tessloff & Kondoo", "Bereich: Tessloff & Kondoo")
        };
        ui.label(egui::RichText::new(store_sub).size(11.0).color(p.muted));
        self.set_tiptoi_mode(next);
    }

    /// Unified switcher over all connected BOOKii and tiptoi pens; picking a pen also switches
    /// to its store so books never mix across pen families.
    fn connected_pens_panel(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let total_pens = self.bookii_pens.len() + self.tip.pens.len();
        if total_pens == 0 {
            return;
        }
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(if total_pens > 1 {
                t("CONNECTED PENS (SWITCH)", "ANGESCHLOSSENE STIFTE (WECHSELN)")
            } else {
                t("CONNECTED PEN", "ANGESCHLOSSENER STIFT")
            })
            .size(10.5)
            .color(p.muted)
            .strong(),
        );
        ui.add_space(3.0);

        let cur_bookii = self.pen.as_ref().map(|s| s.root.clone());
        let mut pick_bookii: Option<PathBuf> = None;
        for b in &self.bookii_pens {
            let sel = !self.tiptoi_mode && cur_bookii.as_ref() == Some(&b.root);
            let resp = egui::Frame::NONE
                .fill(if sel { p.accent_soft } else { p.surface })
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if sel { p.accent.linear_multiply(0.6) } else { p.border },
                ))
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&b.label)
                                .size(12.0)
                                .strong()
                                .color(if sel { p.accent } else { p.text }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            pill(ui, "BOOKii", p.muted, p.surface_alt);
                        });
                    });
                })
                .response
                .interact(egui::Sense::click());
            if resp.clicked() {
                pick_bookii = Some(b.root.clone());
            }
            ui.add_space(3.0);
        }
        if let Some(root) = pick_bookii {
            self.set_tiptoi_mode(false);
            if cur_bookii.as_ref() != Some(&root) {
                let _ = self.worker.cmd_tx.send(Command::ScanPen(Some(root)));
            }
        }

        let cur_tip = self.tip.pen().map(|x| x.key());
        let mut pick_tip: Option<String> = None;
        for t in &self.tip.pens {
            let k = t.key();
            let sel = self.tiptoi_mode && cur_tip.as_deref() == Some(k.as_str());
            let resp = egui::Frame::NONE
                .fill(if sel { p.accent_soft } else { p.surface })
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if sel { p.accent.linear_multiply(0.6) } else { p.border },
                ))
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(t.display_name())
                                .size(12.0)
                                .strong()
                                .color(if sel { p.accent } else { p.text }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            pill(ui, "tiptoi", p.muted, p.surface_alt);
                        });
                    });
                })
                .response
                .interact(egui::Sense::click());
            if resp.clicked() {
                pick_tip = Some(k);
            }
            ui.add_space(3.0);
        }
        if let Some(k) = pick_tip {
            self.set_tiptoi_mode(true);
            self.tip.select_key(k);
        }
    }

    fn nav_item(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        tab: Tab,
        label: &str,
        badge: Option<&str>,
        highlight: bool,
    ) {
        let selected = self.tab == tab
            && !(tab == Tab::Catalog && self.cat_show_kondoo && !self.cat_show_tessloff);
        let fill = if selected {
            p.accent_soft
        } else {
            egui::Color32::TRANSPARENT
        };
        let stroke = if selected {
            egui::Stroke::new(1.0_f32, p.accent.linear_multiply(0.5))
        } else {
            egui::Stroke::NONE
        };
        let resp = egui::Frame::NONE
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let color = if selected { p.accent } else { p.text };
                    ui.label(egui::RichText::new(label).color(color).size(13.5).strong());
                    if let Some(b) = badge {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (fg, bg) = if highlight {
                                (p.accent, p.accent_soft)
                            } else {
                                (p.muted, p.surface_alt)
                            };
                            pill(ui, b, fg, bg);
                        });
                    }
                });
            })
            .response
            .interact(egui::Sense::click());
        if resp.clicked() {
            if tab == Tab::Catalog {
                self.cat_show_kondoo = true;
                self.cat_show_tessloff = true;
            }
            self.tab = tab;
        }
    }

    fn render_transfer_dock(&mut self, ui: &mut egui::Ui, p: &Palette, active_ids: &[TaskId]) {
        let mut total_bytes: u64 = 0;
        let mut done_bytes: u64 = 0;
        let mut combined_speed = 0.0;
        for id in active_ids {
            if let Some(t) = self.tasks.get(id) {
                total_bytes += t.total;
                done_bytes += t.pos.min(t.total.max(t.pos));
                combined_speed += t.speed_bps();
            }
        }
        ui.horizontal(|ui| {
            let lead = self.tasks.get(&active_ids[0]);
            let lead_label = lead.map(|t| task_title(&t.label)).unwrap_or("");
            let title = if active_ids.len() == 1 {
                if lead_label.is_empty() { t("Working...", "Arbeite…").to_string() } else { lead_label.to_string() }
            } else {
                tf!("{} active tasks - {}", "{} aktive Aufgaben – {}", active_ids.len(), lead_label)
            };
            ui.label(egui::RichText::new(title).strong().color(p.text));
            if let Some(t) = lead {
                let is_flush = matches!(t.phase, Phase::FlushingFlash | Phase::Retrying { .. });
                pill(
                    ui,
                    &t.phase.short_label(),
                    if is_flush { p.warn } else { p.accent },
                    if is_flush { p.warn_soft } else { p.accent_soft },
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(egui::RichText::new(t("Cancel All", "Alle abbrechen")).color(p.danger))
                    .clicked()
                {
                    self.cancel_transfers();
                    self.tip.cancel_active();
                }
                if ui.button("Details").clicked() {
                    self.tab = Tab::Transfers;
                }
                if combined_speed > 0.0 {
                    ui.label(
                        egui::RichText::new(format!("{}/s", human(combined_speed as u64)))
                            .color(p.muted)
                            .monospace(),
                    );
                }
                if total_bytes > 0 {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} / {}",
                            human(done_bytes),
                            human(total_bytes)
                        ))
                        .color(p.muted)
                        .monospace(),
                    );
                }
            });
        });

        ui.add_space(6.0);
        if total_bytes > 0 {
            let frac = (done_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_height(8.0)
                    .fill(p.accent)
                    .show_percentage(),
            );
        } else {
            ui.add(
                egui::ProgressBar::new(0.0)
                    .desired_height(6.0)
                    .animate(true)
                    .fill(p.accent),
            );
        }
    }

    fn render_on_pen(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(pen) = self.pen.clone() else {
            ui.centered_and_justified(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new(t("No Pen Connected", "Kein Stift angeschlossen")).size(20.0).strong());
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(
                                "Plug your pen into USB - it will appear here automatically.",
                            )
                            .color(p.muted),
                        );
                        ui.add_space(12.0);
                        if ui
                            .add(primary_button(p, t("Browse Unified Catalog", "Katalog ansehen")))
                            .clicked()
                        {
                            self.tab = Tab::Catalog;
                        }
                    });
                });
            });
            return;
        };

        // Header bar.
        ui.horizontal(|ui| {
            ui.heading(egui::RichText::new(t("On Pen", "Auf dem Stift")).size(22.0).strong());
            ui.label(
                egui::RichText::new(format!(
                    "{} books · {}",
                    pen.books.len(),
                    human(pen.books.iter().filter_map(|b| b.kii_len).sum())
                ))
                .color(p.muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(t("Import .kii / .zip...", ".kii / .zip importieren…"))
                    .clicked()
                    && let Some(files) = rfd::FileDialog::new()
                        .add_filter("Pen book files", &["kii", "zip", "png", "txt"])
                        .pick_files()
                {
                    let n = files.len();
                    self.dispatch_pen_job(
                        tf!("Import {n} book file(s)", "{n} Buchdatei(en) importieren"),
                        Command::ImportLocalBooks {
                            pen: pen.root.clone(),
                            files,
                        },
                    );
                }
                if !pen.junk.is_empty()
                    && ui
                        .button(
                            egui::RichText::new(tf!("Clean {} junk", "{} Reste entfernen", pen.junk.len()))
                                .color(p.warn),
                        )
                        .clicked()
                {
                    self.dispatch_pen_job(
                        t("Clean junk", "Reste entfernen").into(),
                        Command::CleanJunk {
                            pen: pen.root.clone(),
                        },
                    );
                }
                if ui
                    .button(if self.grid_view { t("List", "Liste") } else { t("Grid", "Kacheln") })
                    .clicked()
                {
                    self.grid_view = !self.grid_view;
                }
                if ui
                    .add_enabled(!self.plan_loading, egui::Button::new(t("Check Updates", "Updates suchen")))
                    .clicked()
                {
                    self.trigger_check_updates(false);
                }
            });
        });

        // Human-readable tapped-missing-books callout with per-book Download & Dismiss.
        if !pen.tbd.is_empty() {
            ui.add_space(6.0);
            egui::Frame::NONE
                .fill(p.accent_soft)
                .stroke(egui::Stroke::new(1.0_f32, p.accent.linear_multiply(0.5)))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(tf!("Missing book(s) tapped with your pen ({}):", "Mit dem Stift angetippte, fehlende Bücher ({}):",
                                pen.tbd.len()
                            ))
                            .color(p.accent)
                            .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.has_active_tasks(),
                                    primary_button(p, t("Download All", "Alle laden")),
                                )
                                .clicked()
                            {
                                if self.plan.as_ref().map(|pl| pl.total_jobs()).unwrap_or(0) > 0 {
                                    self.trigger_run_plan();
                                } else {
                                    self.trigger_check_updates(true);
                                }
                            }
                        });
                    });
                    ui.add_space(4.0);
                    let mut dismiss_mid: Option<String> = None;
                    let mut download_mid: Option<String> = None;
                    for mid in &pen.tbd {
                        let label = self.resolve_mid_label(mid);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(&label).color(p.text)).wrap(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .small_button(t("Dismiss", "Ausblenden"))
                                        .on_hover_text(
                                            "Remove from pen TBD.TXT without downloading",
                                        )
                                        .clicked()
                                    {
                                        dismiss_mid = Some(mid.clone());
                                    }
                                    let is_pending = self.pending_mids.contains(&mid5(mid));
                                    if is_pending {
                                        pill(ui, t("In progress", "In Arbeit"), p.accent, p.accent_soft);
                                    } else if ui
                                        .small_button(t("Download", "Laden"))
                                        .clicked()
                                    {
                                        download_mid = Some(mid.clone());
                                    }
                                },
                            );
                        });
                    }
                    if let Some(mid) = dismiss_mid {
                        self.worker
                            .cancelled_mids
                            .lock()
                            .unwrap()
                            .insert(mid.clone());
                        if let Some(p_snap) = &mut self.pen {
                            p_snap.tbd.retain(|m| m != &mid);
                        }
                        if let Some(pl) = &mut self.plan {
                            pl.tess
                                .jobs
                                .retain(|j| j.tbd_mid.as_deref() != Some(mid.as_str()));
                            pl.kondoo.retain(|(it, _)| it.mid != mid);
                        }
                        let _ = self.worker.cmd_tx.send(Command::DismissTbd {
                            pen: pen.root.clone(),
                            mid,
                        });
                    }
                    if let Some(mid) = download_mid {
                        if let Some(entry) = self.catalog.iter().find(|e| e.mid == mid).cloned() {
                            self.dispatch_catalog_install(pen.root.clone(), vec![entry], None, true);
                        } else {
                            self.trigger_check_updates(true);
                        }
                    }
                });
        }

        // Search + type filters.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.pen_query)
                    .hint_text(t("Search books on pen by title, MID, publisher...", "Bücher auf dem Stift suchen (Titel, MID, Verlag)…"))
                    .desired_width(320.0),
            );
            for kind in ["All", "Buch", "Spiel", "Lernmaterial", "Archiv"] {
                let sel = self.pen_type_filter == kind;
                let shown = if kind == "All" { t("All", "Alle") } else { kind };
                if ui.selectable_label(sel, shown).clicked() {
                    self.pen_type_filter = kind.into();
                }
            }
        });

        ui.add_space(10.0);
        let q = self.pen_query.to_lowercase();
        let update_mids: BTreeSet<String> = self
            .plan
            .as_ref()
            .map(|pl| {
                pl.tess
                    .jobs
                    .iter()
                    .filter_map(|j| j.tbd_mid.clone())
                    .chain(pl.kondoo.iter().map(|(i, _)| i.mid.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let filtered: Vec<Book> = pen
            .books
            .iter()
            .filter(|b| {
                let kind = b.meta.get("Type").map(|s| s.as_str()).unwrap_or("Buch");
                let type_ok = self.pen_type_filter == "All"
                    || kind.eq_ignore_ascii_case(&self.pen_type_filter);
                let hay = format!(
                    "{} {} {}",
                    b.mid,
                    b.title(),
                    b.meta.get("Publisher").map(|s| s.as_str()).unwrap_or("")
                );
                let q_ok = crate::search::matches(&q, &hay);
                type_ok && q_ok
            })
            .cloned()
            .collect();

        for b in &filtered {
            if b.has_png {
                self.covers.request(&b.mid, Some(b.path("png")), None);
            }
        }

        let pen_root = pen.root.clone();
        let mut to_delete: Option<Book> = None;

        if self.grid_view {
            covers::grid(ui, &filtered, |ui, b, card_w| {
                if self.render_pen_book_card(ui, p, b, update_mids.contains(&b.mid), card_w) {
                    to_delete = Some(b.clone());
                }
            });
        } else {
            covers::list(ui, &filtered, |ui, b| {
                if self.render_pen_book_row(ui, p, b, update_mids.contains(&b.mid)) {
                    to_delete = Some(b.clone());
                }
            });
        }

        if let Some(book) = to_delete {
            self.execute_delete_book(pen_root, book);
        }
    }

    /// Returns true if the user confirmed deletion of `b`.
    fn render_pen_book_card(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        b: &Book,
        has_update: bool,
        card_w: f32,
    ) -> bool {
        let mut confirmed = false;
        let publisher = b.meta.get("Publisher").map(|s| s.as_str()).unwrap_or("Unknown publisher");
        let confirm = &mut self.confirm_delete_mid;
        covers::card(ui, p, &self.covers, &b.mid, (b.title(), publisher), card_w, |ui| {
            pill(ui, &b.mid, p.muted, p.surface_alt);
            if let Some(len) = b.kii_len {
                pill(ui, &human(len), p.muted, p.surface_alt);
            }
            if has_update {
                pill(ui, t("Update", "Aktualisieren"), p.warn, p.warn_soft);
            } else if b.kii_len.is_none() || !b.has_png || !b.has_txt {
                pill(ui, t("Missing files", "Dateien fehlen"), p.warn, p.warn_soft);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                confirmed = delete_buttons(ui, p, confirm, &b.mid);
            });
        });
        confirmed
    }

    fn render_pen_book_row(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        b: &Book,
        has_update: bool,
    ) -> bool {
        let mut confirmed = false;
        let confirm = &mut self.confirm_delete_mid;
        let detail = format!(
            "{} · {} · v{}",
            b.mid,
            b.meta.get("Publisher").map(|s| s.as_str()).unwrap_or(""),
            b.version().map(|v| v.to_string()).unwrap_or_else(|| "-".into())
        );
        covers::row(
            ui,
            p,
            &self.covers,
            &b.mid,
            b.title(),
            |ui| {
                ui.label(egui::RichText::new(detail).size(11.5).color(p.muted));
            },
            |ui| {
                confirmed = delete_buttons(ui, p, confirm, &b.mid);
                if let Some(len) = b.kii_len {
                    ui.label(egui::RichText::new(human(len)).monospace().color(p.muted));
                }
                if has_update {
                    pill(ui, t("Update available", "Update verfügbar"), p.warn, p.warn_soft);
                }
            },
        );
        confirmed
    }

    fn render_catalog(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let kondoo_total = self.catalog.iter().filter(|e| e.kondoo.is_some()).count();
        let tess_total = self.catalog.iter().filter(|e| e.tessloff.is_some()).count();

        ui.horizontal(|ui| {
            ui.heading(egui::RichText::new(t("Catalogs", "Kataloge")).size(22.0).strong());
            ui.label(egui::RichText::new(t("Enable or combine book catalogs below", "Kataloge unten ein- oder zusammenschalten")).color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if self.grid_view { t("List", "Liste") } else { t("Grid", "Kacheln") }).clicked() {
                    self.grid_view = !self.grid_view;
                }
                if ui
                    .add_enabled(!self.catalog_loading, egui::Button::new(t("Refresh Catalog", "Katalog neu laden")))
                    .clicked()
                {
                    self.catalog_loading = true;
                    let _ = self.worker.cmd_tx.send(Command::LoadCatalog {
                        refresh: true,
                        with_kondoo: self.cfg.include_kondoo,
                    });
                }
                let can_install = self.pen.is_some()
                    && self
                        .catalog
                        .iter()
                        .any(|e| e.kondoo.is_some() && !self.pending_mids.contains(&mid5(&e.mid)));
                if ui
                    .add_enabled(can_install, primary_button(p, t("Install All Kondoo", "Alle Kondoo installieren")))
                    .clicked()
                    && let Some(pen) = &self.pen
                {
                    let entries: Vec<_> = self
                        .catalog
                        .iter()
                        .filter(|e| e.kondoo.is_some())
                        .cloned()
                        .collect();
                    let root = pen.root.clone();
                    self.dispatch_catalog_install(root, entries, Some(true), true);
                }
            });
        });

        // Catalog Source Selector bar (explicit checkboxes/toggles per catalog!).
        ui.add_space(8.0);
        card_frame(p)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(t("Active catalogs:", "Aktive Kataloge:"))
                            .strong()
                            .color(p.muted),
                    );
                    let show_k = self.cat_show_kondoo;
                    let show_t = self.cat_show_tessloff;
                    ui.toggle_value(
                        &mut self.cat_show_kondoo,
                        egui::RichText::new(format!(
                            "{} Kondoo Verlag ({kondoo_total})",
                            if show_k { "[x]" } else { "[ ]" }
                        ))
                        .color(if show_k { p.kondoo } else { p.muted })
                        .strong(),
                    );
                    ui.toggle_value(
                        &mut self.cat_show_tessloff,
                        egui::RichText::new(format!(
                            "{} Tessloff Media Server ({tess_total})",
                            if show_t { "[x]" } else { "[ ]" }
                        ))
                        .color(if show_t { p.accent } else { p.muted })
                        .strong(),
                    );
                    ui.separator();
                    if ui.small_button(t("Only Kondoo", "Nur Kondoo")).clicked() {
                        self.cat_show_kondoo = true;
                        self.cat_show_tessloff = false;
                        self.cat_publisher = "All".into();
                    }
                    if ui.small_button(t("Only Tessloff", "Nur Tessloff")).clicked() {
                        self.cat_show_kondoo = false;
                        self.cat_show_tessloff = true;
                        self.cat_publisher = "All".into();
                    }
                    if ui.small_button(t("Both", "Beide")).clicked() {
                        self.cat_show_kondoo = true;
                        self.cat_show_tessloff = true;
                        self.cat_publisher = "All".into();
                    }
                });
            });

        ui.add_space(6.0);
        // Search + Publisher filter + Pen presence filter.
        let mut publishers: BTreeMap<String, usize> = BTreeMap::new();
        for e in &self.catalog {
            if !e.publisher.trim().is_empty() {
                *publishers.entry(e.publisher.clone()).or_insert(0) += 1;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.catalog_query)
                    .hint_text(t("Search title, MID, publisher, ISBN...", "Titel, MID, Verlag, ISBN suchen…"))
                    .desired_width(300.0),
            );
            egui::ComboBox::from_id_salt("publisher_filter")
                .selected_text(if self.cat_publisher == "All" { t("Publisher: All", "Verlag: alle").to_string() } else { tf!("Publisher: {}", "Verlag: {}", self.cat_publisher) })
                .width(230.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.cat_publisher, "All".into(), "All publishers");
                    for (pub_name, count) in &publishers {
                        ui.selectable_value(
                            &mut self.cat_publisher,
                            pub_name.clone(),
                            format!("{pub_name} ({count})"),
                        );
                    }
                });
            for (f, label) in [
                (PenPresenceFilter::All, t("All", "Alle")),
                (PenPresenceFilter::NotOnPen, t("Not on Pen", "Nicht auf dem Stift")),
                (PenPresenceFilter::OnPen, t("On Pen", "Auf dem Stift")),
            ] {
                if ui.selectable_label(self.cat_presence == f, label).clicked() {
                    self.cat_presence = f;
                }
            }
        });

        if self.catalog_loading {
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Loading Tessloff + Kondoo catalogs...", "Lade Tessloff- und Kondoo-Katalog…"));
            });
            return;
        }
        if let Some(err) = &self.catalog_error {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(err).color(p.danger));
        }

        let on_pen: BTreeSet<String> = self
            .pen
            .as_ref()
            .map(|s| s.books.iter().map(|b| b.mid.clone()).collect())
            .unwrap_or_default();

        let filtered: Vec<index::Entry> = self
            .catalog
            .iter()
            .filter(|e| {
                let src_ok = (self.cat_show_kondoo && e.kondoo.is_some())
                    || (self.cat_show_tessloff && e.tessloff.is_some());
                let pub_ok = self.cat_publisher == "All" || e.publisher == self.cat_publisher;
                let q_ok = self.catalog_query.is_empty() || index::matches(e, &self.catalog_query);
                let pres_ok = match self.cat_presence {
                    PenPresenceFilter::All => true,
                    PenPresenceFilter::OnPen => on_pen.contains(&e.mid),
                    PenPresenceFilter::NotOnPen => !on_pen.contains(&e.mid),
                };
                src_ok && pub_ok && q_ok && pres_ok
            })
            .cloned()
            .collect();

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(tf!("{} matching title(s)", "{} passende Titel", filtered.len()))
                .size(11.5)
                .color(p.muted),
        );
        ui.add_space(4.0);

        let pen_root = self.pen.as_ref().map(|s| s.root.clone());
        let pending_mids = &self.pending_mids;
        let prefer_kondoo_default = self.cat_show_kondoo && !self.cat_show_tessloff;

        let mut install: Option<(PathBuf, index::Entry, Option<bool>)> = None;
        let grid_view = self.grid_view;
        let covers_store = &mut self.covers;
        let mut entry_ui = |ui: &mut egui::Ui, e: &index::Entry, card_w: Option<f32>| {
            let url = e.tessloff.as_ref().map(|(m, _)| m.png_url());
            covers_store.request(&e.mid, None, url);
            let installed = on_pen.contains(&e.mid);
            let in_progress = pending_mids.contains(&mid5(&e.mid));
            let pills = |ui: &mut egui::Ui| {
                if installed {
                    pill(ui, t("On Pen", "Auf dem Stift"), p.success, p.success_soft);
                }
                if let Some((_, v)) = &e.tessloff {
                    pill(ui, &format!("Tessloff v{v}"), p.accent, p.accent_soft);
                }
                if let Some(k) = &e.kondoo {
                    pill(ui, &format!("Kondoo ({})", human(k.zip_len)), p.kondoo, p.kondoo_soft);
                }
            };
            let mut buttons = |ui: &mut egui::Ui| {
                let Some(root) = &pen_root else {
                    ui.label(egui::RichText::new(t("Connect pen", "Stift anschließen")).size(11.0).color(p.muted));
                    return;
                };
                if in_progress {
                    pill(ui, t("In progress", "In Arbeit"), p.accent, p.accent_soft);
                    return;
                }
                let label = if installed { "Reinstall" } else { "Install" };
                if ui.add(primary_button(p, label)).clicked() {
                    install = Some((root.clone(), e.clone(), prefer_kondoo_default.then_some(true)));
                }
                if e.tessloff.is_some()
                    && e.kondoo.is_some()
                    && !prefer_kondoo_default
                    && ui.button(t("via Kondoo", "über Kondoo")).clicked()
                {
                    install = Some((root.clone(), e.clone(), Some(true)));
                }
            };
            let sub = if e.kind.is_empty() {
                format!("{} · {}", e.mid, e.publisher)
            } else {
                format!("{} · {} · {}", e.mid, e.publisher, e.kind)
            };
            match card_w {
                Some(w) => covers::card(ui, p, covers_store, &e.mid, (&e.title, &sub), w, |ui| {
                    pills(ui);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| buttons(ui));
                }),
                None => covers::row(
                    ui,
                    p,
                    covers_store,
                    &e.mid,
                    &e.title,
                    |ui| {
                        ui.label(egui::RichText::new(&sub).size(11.5).color(p.muted));
                        pills(ui);
                    },
                    |ui| buttons(ui),
                ),
            }
        };
        if grid_view {
            covers::grid(ui, &filtered, |ui, e, w| entry_ui(ui, e, Some(w)));
        } else {
            covers::list(ui, &filtered, |ui, e| entry_ui(ui, e, None));
        }
        if let Some((root, e, prefer)) = install {
            self.dispatch_catalog_install(root, vec![e], prefer, false);
        }
    }

    fn render_transfers(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.heading(
                egui::RichText::new(t("Transfers & Live Diagnostics", "Übertragungen & Live-Diagnose"))
                    .size(22.0)
                    .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if (self.has_active_tasks() || !self.queued_cmds.is_empty())
                    && ui
                        .button(egui::RichText::new(t("Cancel Active", "Laufende abbrechen")).color(p.danger))
                        .clicked()
                {
                    self.cancel_transfers();
                }
                if ui
                    .add_enabled(
                        self.pen.is_some() && !self.plan_loading,
                        egui::Button::new(t("Re-check Updates", "Updates erneut prüfen")),
                    )
                    .clicked()
                {
                    self.trigger_check_updates(false);
                }
            });
        });

        if !self.queued_cmds.is_empty() {
            let names: Vec<&str> = self.queued_cmds.iter().map(|(l, _)| l.as_str()).collect();
            ui.label(
                egui::RichText::new(tf!("Next: {}", "Danach: {}", names.join(", ")))
                    .size(11.5)
                    .color(p.muted),
            );
        }

        ui.add_space(10.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(t("Pending Pen Updates & Missing Books", "Offene Updates & fehlende Bücher"))
                            .size(15.0)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let jobs = self.plan.as_ref().map(|pl| pl.total_jobs()).unwrap_or(0);
                        if jobs > 0
                            && ui
                                .add_enabled(
                                    !self.has_active_tasks(),
                                    primary_button(p, &tf!("Download All ({jobs})", "Alle laden ({jobs})")),
                                )
                                .clicked()
                        {
                            self.trigger_run_plan();
                        }
                    });
                });
                ui.add_space(6.0);
                if self.plan_loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            "Querying Tessloff + Kondoo servers and checking file sizes (HEAD)...",
                        );
                    });
                } else if let Some(err) = &self.plan_error {
                    ui.label(egui::RichText::new(err).color(p.danger));
                } else if let Some(plan) = self.plan.clone() {
                    if plan.total_jobs() == 0 {
                        ui.label(
                            egui::RichText::new(t("Everything on the pen is up to date.", "Alles auf dem Stift ist aktuell."))
                                .color(p.success),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(format!(
                                "{} transfer(s), {} total",
                                plan.total_jobs(),
                                human(plan.total_bytes())
                            ))
                            .color(p.muted),
                        );
                        ui.add_space(4.0);
                        let mut skip_tess: Option<usize> = None;
                        let mut skip_kondoo: Option<usize> = None;
                        let mut dismiss_tbd_mid: Option<String> = None;
                        for (idx, j) in plan.tess.jobs.iter().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                pill(ui, "Tessloff", p.accent, p.accent_soft);
                                ui.label(egui::RichText::new(&j.label).strong());
                                ui.label(
                                    egui::RichText::new(human(j.size))
                                        .monospace()
                                        .color(p.muted),
                                );
                                ui.label(egui::RichText::new(&j.reason).color(p.muted));
                                if ui.small_button(t("Skip", "Überspringen")).clicked() {
                                    skip_tess = Some(idx);
                                    if j.reason.contains("TBD.TXT") {
                                        dismiss_tbd_mid = j.tbd_mid.clone();
                                    }
                                }
                            });
                        }
                        for (idx, (it, why)) in plan.kondoo.iter().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                pill(ui, "Kondoo", p.kondoo, p.kondoo_soft);
                                ui.label(
                                    egui::RichText::new(format!("{} {}", it.mid, it.title))
                                        .strong(),
                                );
                                ui.label(
                                    egui::RichText::new(human(it.zip_len))
                                        .monospace()
                                        .color(p.muted),
                                );
                                ui.label(egui::RichText::new(why).color(p.muted));
                                if ui.small_button(t("Skip", "Überspringen")).clicked() {
                                    skip_kondoo = Some(idx);
                                    if why.contains("TBD.TXT") {
                                        dismiss_tbd_mid = Some(it.mid.clone());
                                    }
                                }
                            });
                        }
                        if (skip_tess.is_some() || skip_kondoo.is_some())
                            && let Some(pl) = &mut self.plan
                        {
                            if let Some(i) = skip_tess {
                                pl.tess.jobs.remove(i);
                            }
                            if let Some(i) = skip_kondoo {
                                pl.kondoo.remove(i);
                            }
                        }
                        if let (Some(mid), Some(pen_snap)) = (dismiss_tbd_mid, &self.pen) {
                            let _ = self.worker.cmd_tx.send(Command::DismissTbd {
                                pen: pen_snap.root.clone(),
                                mid,
                            });
                        }
                    }
                    for n in &plan.tess.notes {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("note: {n}"))
                                    .size(11.5)
                                    .color(p.muted),
                            )
                            .wrap(),
                        );
                    }
                } else {
                    ui.label(
                        egui::RichText::new(t("Connect a pen and click Re-check Updates.", "Stift anschließen und „Updates erneut prüfen“ klicken."))
                            .color(p.muted),
                    );
                }
            });

            ui.add_space(12.0);

            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("Transfer Queue", "Warteschlange")).size(15.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(t("Clear Finished", "Fertige entfernen")).clicked() {
                            self.tasks.retain(|_, t| t.finished.is_none());
                        }
                    });
                });
                ui.add_space(6.0);
                if self.tasks.is_empty() {
                    ui.label(egui::RichText::new(t("No transfers yet.", "Noch keine Übertragungen.")).color(p.muted));
                } else {
                    for t in self.tasks.values().rev() {
                        egui::Frame::NONE
                            .fill(p.surface_alt)
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(task_title(&t.label)).strong());
                                    let (fg, bg) = match &t.phase {
                                        Phase::Done => (p.success, p.success_soft),
                                        Phase::Failed(_) | Phase::Cancelled => {
                                            (p.danger, p.danger_soft)
                                        }
                                        Phase::FlushingFlash | Phase::Retrying { .. } => {
                                            (p.warn, p.warn_soft)
                                        }
                                        _ => (p.accent, p.accent_soft),
                                    };
                                    pill(ui, &t.phase.short_label(), fg, bg);
                                    if let Some(d) = t.stalled_for() {
                                        pill(
                                            ui,
                                            &tf!("waiting for the pen… {}s", "warte auf den Stift… {}s", d.as_secs()),
                                            p.warn,
                                            p.warn_soft,
                                        );
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if let Some(eta) = t.eta_secs() {
                                                ui.label(
                                                    egui::RichText::new(tf!("ETA {eta}s", "noch {eta} s"))
                                                        .monospace()
                                                        .color(p.muted),
                                                );
                                            }
                                            let spd = t.speed_bps();
                                            if spd > 0.0 && t.finished.is_none() {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{}/s",
                                                        human(spd as u64)
                                                    ))
                                                    .monospace()
                                                    .color(p.accent),
                                                );
                                            }
                                            if t.total > 0 {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{} / {}",
                                                        human(t.pos),
                                                        human(t.total)
                                                    ))
                                                    .monospace()
                                                    .color(p.muted),
                                                );
                                            }
                                        },
                                    );
                                });
                                if t.stalled_for().is_some_and(|d| d >= Duration::from_secs(20)) {
                                    ui.label(
                                        egui::RichText::new(
                                            "The pen is not accepting data right now. Otter keeps waiting and retries the file if \
                                             the pen resets. If this keeps happening at the same point, try another USB port or \
                                             cable (no hub); the pen's memory may be failing there.",
                                        )
                                        .size(11.5)
                                        .color(p.warn),
                                    );
                                }
                                ui.add_space(4.0);
                                if t.total > 0 {
                                    let frac = (t.pos as f32 / t.total as f32).clamp(0.0, 1.0);
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .desired_height(6.0)
                                            .fill(p.accent),
                                    );
                                } else if t.finished.is_none() {
                                    ui.add(
                                        egui::ProgressBar::new(0.0)
                                            .desired_height(5.0)
                                            .animate(true)
                                            .fill(p.accent),
                                    );
                                }
                                if let Some((ok, msg, elapsed)) = &t.finished {
                                    let col = if *ok { p.success } else { p.danger };
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{msg} ({:.1}s)",
                                            elapsed.as_secs_f32()
                                        ))
                                        .size(11.5)
                                        .color(col),
                                    );
                                }
                            });
                        ui.add_space(6.0);
                    }
                }
            });

            ui.add_space(12.0);

            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("Activity Log", "Protokoll")).size(15.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(t("Copy", "Kopieren")).clicked() {
                            let all = self
                                .logs
                                .iter()
                                .map(|l| format!("[{}] {}", l.time, l.text))
                                .collect::<Vec<_>>()
                                .join("\n");
                            ui.ctx().copy_text(all);
                        }
                        if ui.small_button(t("Clear", "Leeren")).clicked() {
                            self.logs.clear();
                        }
                    });
                });
                ui.add_space(6.0);
                for l in self.logs.iter().rev().take(40) {
                    let col = match l.level {
                        LogLevel::Info => p.muted,
                        LogLevel::Warn => p.warn,
                        LogLevel::Error => p.danger,
                    };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("[{}] {}", l.time, l.text))
                                .monospace()
                                .size(11.5)
                                .color(col),
                        )
                        .wrap(),
                    );
                }
            });
        });
    }

    fn render_music(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(pen) = self.pen.clone() else {
            ui.label(
                egui::RichText::new(t("Connect a pen to manage music and recordings.", "Stift anschließen, um Musik und Aufnahmen zu verwalten.")).color(p.muted),
            );
            return;
        };

        ui.horizontal(|ui| {
            ui.heading(
                egui::RichText::new(t("Music & Recordings", "Musik & Aufnahmen"))
                    .size(22.0)
                    .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(primary_button(p, t("Add MP3 / WAV...", "MP3 / WAV hinzufügen…")))
                    .clicked()
                    && let Some(files) = rfd::FileDialog::new()
                        .add_filter("Audio", &["mp3", "wav"])
                        .pick_files()
                {
                    let n = files.len();
                    self.dispatch_pen_job(
                        tf!("Add {n} track(s)", "{n} Musiktitel hinzufügen"),
                        Command::AddMusic {
                            pen: pen.root.clone(),
                            files,
                        },
                    );
                }
            });
        });
        ui.label(egui::RichText::new(t("Tip: Drag & drop .mp3 or .wav files anywhere onto the window to copy them to mp3/.", "Tipp: .mp3- oder .wav-Dateien einfach ins Fenster ziehen, sie werden nach mp3/ kopiert.")).size(12.0).color(p.muted));
        ui.add_space(10.0);

        if let Some(track) = self.confirm_delete_music.clone() {
            egui::Frame::NONE
                .fill(p.danger_soft)
                .stroke(egui::Stroke::new(1.0_f32, p.danger))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(tf!("Delete {} from pen?", "{} vom Stift löschen?",
                                track.file_name().unwrap_or_default().to_string_lossy()
                            ))
                            .color(p.danger)
                            .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(t("Cancel", "Abbrechen")).clicked() {
                                self.confirm_delete_music = None;
                            }
                            if ui
                                .button(
                                    egui::RichText::new(t("Confirm Delete", "Löschen bestätigen"))
                                        .color(p.danger)
                                        .strong(),
                                )
                                .clicked()
                            {
                                let _ = self.worker.cmd_tx.send(Command::DeleteMusic {
                                    pen: pen.root.clone(),
                                    path: track,
                                });
                                self.confirm_delete_music = None;
                            }
                        });
                    });
                });
            ui.add_space(8.0);
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(tf!("Music (mp3/) - {} file(s)", "Musik (mp3/) – {} Datei(en)", pen.music.len()))
                        .size(15.0)
                        .strong(),
                );
                ui.add_space(6.0);
                if pen.music.is_empty() {
                    ui.label(
                        egui::RichText::new(t("No MP3/WAV tracks on the pen yet.", "Noch keine MP3/WAV-Titel auf dem Stift.")).color(p.muted),
                    );
                } else {
                    for (path, len) in &pen.music {
                        ui.horizontal(|ui| {
                            let rel = path.strip_prefix(&pen.root).unwrap_or(path);
                            ui.label(egui::RichText::new(rel.display().to_string()).color(p.text));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .small_button(egui::RichText::new(t("Delete", "Löschen")).color(p.danger))
                                        .clicked()
                                    {
                                        self.confirm_delete_music = Some(path.clone());
                                    }
                                    ui.label(
                                        egui::RichText::new(human(*len)).monospace().color(p.muted),
                                    );
                                },
                            );
                        });
                    }
                }
            });

            ui.add_space(12.0);
            self.render_recordings(ui, p, &pen);
        });
    }

    fn backup_recordings(&mut self, rels: Vec<String>) {
        let Some(pen) = &self.pen else { return };
        if rels.is_empty() {
            return;
        }
        let _ = self.worker.cmd_tx.send(Command::BackupRecordings {
            pen: pen.root.clone(),
            dir: self.cfg.recordings_dir(),
            rels,
        });
    }

    /// A backup was made before, but its folder is gone (drive not connected, moved).
    fn recordings_dir_missing(&self) -> bool {
        self.cfg.recordings_backup_made
            && !crate::recordings::library_exists(&self.cfg.recordings_dir())
    }

    /// With "always back up" on, backs up new recordings without asking. Each recording
    /// is tried once per session.
    fn auto_backup_recordings(&mut self) {
        if !self.cfg.always_backup_recordings || self.rec.auto_running || self.recordings_dir_missing() {
            return;
        }
        let Some(pen) = &self.pen else { return };
        let mut rels = vec![];
        for r in &pen.recordings {
            let key = (pen.pen_name.clone(), r.rel.clone(), r.size, r.mtime);
            if !self.rec.backed_up(&pen.pen_name, r) && self.rec.auto_tried.insert(key) {
                rels.push(r.rel.clone());
            }
        }
        if !rels.is_empty() {
            self.rec.auto_running = true;
            self.backup_recordings(rels);
        }
    }

    fn choose_recordings_dir(&mut self) {
        if let Some(d) = rfd::FileDialog::new()
            .set_directory(self.cfg.recordings_dir())
            .pick_folder()
        {
            self.cfg.recordings_backup_made = crate::recordings::library_exists(&d);
            self.cfg.recordings_dir = Some(d);
            let _ = self.cfg.save();
            self.rec.reload(&self.cfg);
            self.rec.auto_tried.clear();
            self.auto_backup_recordings();
        }
    }

    /// Recordings on the pen that are not backed up and not answered "Not now".
    fn unasked_recordings(&self) -> Vec<(String, String, u64, i64)> {
        let Some(pen) = &self.pen else { return vec![] };
        pen.recordings
            .iter()
            .filter(|r| !self.rec.backed_up(&pen.pen_name, r))
            .map(|r| (pen.pen_name.clone(), r.rel.clone(), r.size, r.mtime))
            .filter(|k| !self.rec.not_now.contains(k))
            .collect()
    }

    /// One quiet line in the pen card: new recordings to back up (unless that happens
    /// automatically), or the backup folder is missing. Nothing otherwise; never a popup.
    fn render_recordings_notice(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let small = |t: String, c| egui::RichText::new(t).size(11.5).color(c);
        if self.recordings_dir_missing() {
            ui.add_space(6.0);
            ui.label(small(
                tf!("Recordings backup folder not found: {}. Is its drive connected?", "Sicherungsordner für Aufnahmen nicht gefunden: {}. Ist das Laufwerk angeschlossen?",
                    self.cfg.recordings_dir().display()
                ),
                p.warn,
            ));
            ui.horizontal(|ui| {
                if ui.small_button(t("Choose folder…", "Ordner wählen…")).clicked() {
                    self.choose_recordings_dir();
                }
                if ui
                    .small_button(t("Start a new backup here", "Hier neu sichern"))
                    .on_hover_text(t("Use this folder again; the old backup stays wherever it is", "Diesen Ordner wieder nutzen; die alte Sicherung bleibt, wo sie ist"))
                    .clicked()
                {
                    self.cfg.recordings_backup_made = false;
                    let _ = self.cfg.save();
                    self.rec.auto_tried.clear();
                    self.auto_backup_recordings();
                }
            });
            return;
        }
        if self.cfg.always_backup_recordings || self.rec.auto_running {
            return;
        }
        let new = self.unasked_recordings();
        if new.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.label(small(
            if new.len() == 1 {
                "1 new recording on the pen is not backed up.".into()
            } else {
                format!("{} new recordings on the pen are not backed up.", new.len())
            },
            p.muted,
        ));
        ui.horizontal(|ui| {
            if ui.small_button(t("Back up", "Sichern")).clicked() {
                self.rec.auto_running = true;
                self.backup_recordings(new.iter().map(|k| k.1.clone()).collect());
            }
            if ui.small_button(t("Not now", "Jetzt nicht")).on_hover_text(t("Asked again when there are newer recordings", "Wird bei neueren Aufnahmen wieder gefragt")).clicked() {
                self.rec.not_now.extend(new.iter().cloned());
            }
            if ui
                .small_button(t("Always", "Immer"))
                .on_hover_text(t("Back up new recordings without asking (change under Music & Audio)", "Neue Aufnahmen ohne Nachfrage sichern (änderbar unter Musik & Audio)"))
                .clicked()
            {
                self.cfg.always_backup_recordings = true;
                let _ = self.cfg.save();
                self.auto_backup_recordings();
            }
        });
    }

    fn render_recordings(&mut self, ui: &mut egui::Ui, p: &Palette, pen: &PenSnapshot) {
        let busy = self.has_active_tasks();
        let dir = self.cfg.recordings_dir();
        // On the pen.
        card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let new_n = pen.recordings.iter().filter(|r| !self.rec.backed_up(&pen.pen_name, r)).count();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tf!("Recordings on the pen ({})", "Aufnahmen auf dem Stift ({})", pen.recordings.len()))
                        .size(15.0)
                        .strong(),
                );
                if new_n > 0 {
                    pill(ui, &format!("{new_n} not backed up"), p.warn, p.warn_soft);
                }
            });
            ui.add_space(6.0);
            if pen.recordings.is_empty() {
                ui.label(egui::RichText::new(t("No recordings on the pen.", "Keine Aufnahmen auf dem Stift.")).color(p.muted));
                return;
            }
            ui.horizontal(|ui| {
                if ui.small_button(t("Select all", "Alle auswählen")).clicked() {
                    self.rec.sel_pen = pen.recordings.iter().map(|r| r.rel.clone()).collect();
                }
                if ui.small_button(t("Select not backed up", "Ungesicherte auswählen")).clicked() {
                    self.rec.sel_pen = pen
                        .recordings
                        .iter()
                        .filter(|r| !self.rec.backed_up(&pen.pen_name, r))
                        .map(|r| r.rel.clone())
                        .collect();
                }
                if ui.small_button(t("None", "Keine")).clicked() {
                    self.rec.sel_pen.clear();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = self.rec.sel_pen.len();
                    if ui
                        .add_enabled(n > 0 && !busy, primary_button(p, &tf!("Back up selected ({n})", "Auswahl sichern ({n})")))
                        .clicked()
                    {
                        let rels = self.rec.sel_pen.iter().cloned().collect();
                        self.backup_recordings(rels);
                        self.rec.sel_pen.clear();
                    }
                });
            });
            ui.add_space(4.0);
            for r in &pen.recordings {
                ui.horizontal(|ui| {
                    let mut on = self.rec.sel_pen.contains(&r.rel);
                    if ui.checkbox(&mut on, "").changed() {
                        if on {
                            self.rec.sel_pen.insert(r.rel.clone());
                        } else {
                            self.rec.sel_pen.remove(&r.rel);
                        }
                    }
                    pill(ui, r.kind(), p.accent, p.accent_soft);
                    ui.label(&r.rel);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(human(r.size)).monospace().color(p.muted));
                        if self.rec.backed_up(&pen.pen_name, r) {
                            pill(ui, t("backed up", "gesichert"), p.success, p.success_soft);
                        } else {
                            pill(ui, t("new", "neu"), p.warn, p.warn_soft);
                        }
                    });
                });
            }
        });

        // In the backup.
        ui.add_space(12.0);
        card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tf!("Recordings backup ({})", "Sicherung der Aufnahmen ({})", self.rec.entries.len()))
                        .size(15.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button(t("Change folder…", "Ordner ändern…")).clicked() {
                        self.choose_recordings_dir();
                    }
                    if ui.small_button(t("Open folder", "Ordner öffnen")).clicked() {
                        let _ = std::fs::create_dir_all(&dir);
                        crate::report::open(&dir.display().to_string());
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new(t("Import files…", "Dateien importieren…")).small())
                        .on_hover_text(t("Add recordings from anywhere, e.g. an old backup, to restore them later", "Aufnahmen von woanders hinzufügen, z. B. aus einer alten Sicherung"))
                        .clicked()
                        && let Some(files) = rfd::FileDialog::new()
                            .add_filter("Audio", &["wav", "WAV", "mp3", "MP3", "amr", "AMR"])
                            .pick_files()
                    {
                        let _ = self.worker.cmd_tx.send(Command::ImportRecordings { dir: dir.clone(), files });
                    }
                });
            });
            ui.label(egui::RichText::new(dir.display().to_string()).size(11.0).monospace().color(p.muted));
            if let Some(e) = &self.rec.error {
                ui.label(egui::RichText::new(e).size(11.5).color(p.danger));
            }
            let mut auto = self.cfg.always_backup_recordings;
            if ui
                .checkbox(&mut auto, t("Always back up new recordings automatically", "Neue Aufnahmen immer automatisch sichern"))
                .on_hover_text(t("Off: Otter asks in the pen card when there are new recordings. Nothing in the backup is ever overwritten or deleted.", "Aus: Otter fragt in der Stift-Karte, wenn es neue Aufnahmen gibt. In der Sicherung wird nie etwas überschrieben oder gelöscht."))
                .changed()
            {
                self.cfg.always_backup_recordings = auto;
                let _ = self.cfg.save();
                self.auto_backup_recordings();
            }
            ui.add_space(6.0);
            if self.rec.entries.is_empty() {
                ui.label(egui::RichText::new(t("Nothing backed up yet.", "Noch nichts gesichert.")).color(p.muted));
                return;
            }
            let on_pen: BTreeSet<&str> = pen.recordings.iter().map(|r| r.rel.as_str()).collect();
            ui.horizontal(|ui| {
                if ui.small_button(t("Select all", "Alle auswählen")).clicked() {
                    self.rec.sel_lib = self.rec.entries.iter().map(|e| e.file.clone()).collect();
                }
                let gone: Vec<String> = crate::recordings::gone(&self.rec.entries, &pen.pen_name, &pen.recordings)
                    .into_iter()
                    .map(|e| e.file.clone())
                    .collect();
                if !gone.is_empty()
                    && ui
                        .add_enabled(!busy, egui::Button::new(tf!("Restore deleted from pen ({})", "Vom Stift gelöschte zurückspielen ({})", gone.len())).small())
                        .on_hover_text(t("Put back the newest backup of every recording that is no longer on this pen", "Die neueste Sicherung jeder Aufnahme zurückspielen, die nicht mehr auf dem Stift ist"))
                        .clicked()
                {
                    let _ = self.worker.cmd_tx.send(Command::RestoreRecordings {
                        pen: pen.root.clone(),
                        dir: dir.clone(),
                        files: gone,
                        replace: false,
                    });
                }
                if ui.small_button(t("Select missing on pen", "Auf dem Stift fehlende auswählen")).clicked() {
                    self.rec.sel_lib = self
                        .rec
                        .entries
                        .iter()
                        .filter(|e| !on_pen.contains(e.rel.as_str()))
                        .map(|e| e.file.clone())
                        .collect();
                }
                if ui.small_button(t("None", "Keine")).clicked() {
                    self.rec.sel_lib.clear();
                }
                ui.checkbox(&mut self.rec.replace, t("Replace different files with the same name", "Abweichende Dateien gleichen Namens ersetzen"))
                    .on_hover_text(t("Off: a different recording already on the pen under that name is kept, and the restore of that one is skipped", "Aus: eine andere Aufnahme gleichen Namens auf dem Stift bleibt, diese wird übersprungen"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = self.rec.sel_lib.len();
                    if ui
                        .add_enabled(n > 0 && !busy, primary_button(p, &tf!("Restore to pen ({n})", "Auf den Stift zurückspielen ({n})")))
                        .clicked()
                    {
                        let _ = self.worker.cmd_tx.send(Command::RestoreRecordings {
                            pen: pen.root.clone(),
                            dir: dir.clone(),
                            files: self.rec.sel_lib.iter().cloned().collect(),
                            replace: self.rec.replace,
                        });
                        self.rec.sel_lib.clear();
                    }
                });
            });
            ui.add_space(4.0);
            for e in self.rec.entries.clone() {
                ui.horizontal(|ui| {
                    let mut on = self.rec.sel_lib.contains(&e.file);
                    if ui.checkbox(&mut on, "").changed() {
                        if on {
                            self.rec.sel_lib.insert(e.file.clone());
                        } else {
                            self.rec.sel_lib.remove(&e.file);
                        }
                    }
                    ui.label(&e.file).on_hover_text(tf!("From pen {} as {}\nBacked up {}", "Vom Stift {} als {}\nGesichert {}",
                        e.pen,
                        e.rel,
                        e.added.get(..16).unwrap_or(&e.added).replace('T', " ")
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(human(e.size)).monospace().color(p.muted));
                        if !on_pen.contains(e.rel.as_str()) {
                            pill(ui, t("not on pen", "nicht auf dem Stift"), p.warn, p.warn_soft);
                        }
                    });
                });
            }
        });
    }

    fn render_device(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.heading(
            egui::RichText::new(t("Device, Auto-Update & Bluetooth", "Gerät, Updates & Bluetooth"))
                .size(22.0)
                .strong(),
        );
        ui.add_space(10.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Sprache / Language").size(15.0).strong());
                    for (code, name) in [("de", "Deutsch"), ("en", "English")] {
                        if ui.selectable_label(self.cfg.language == code, name).clicked() && self.cfg.language != code {
                            self.cfg.language = code.into();
                            crate::lang::set_german(code == "de");
                            self.tip.reset_filters();
                            let _ = self.cfg.save();
                        }
                    }
                });
            });
            ui.add_space(10.0);
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new(t("Sync & Download Engine", "Abgleich & Downloads")).size(15.0).strong());
                ui.add_space(6.0);
                let mut changed = false;
                changed |= ui
                    .checkbox(&mut self.cfg.auto_sync_on_connect, t("Auto-sync & update pen automatically when plugged in", "Stift beim Einstecken automatisch abgleichen und aktualisieren"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.cfg.include_kondoo, t("Include Kondoo Verlag books in catalog & updates", "Kondoo-Bücher in Katalog und Updates einbeziehen"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.cfg.include_software_updates, t("Include pen firmware (firmwareV*.bin) & CD image (imageisoV*.iso) updates", "Firmware- (firmwareV*.bin) und CD-Image-Updates (imageisoV*.iso) einbeziehen"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.cfg.keep_cache, t("Keep verified local download cache (~/.cache/otter) for instant reinstalls", "Geprüfte Downloads zwischenspeichern (~/.cache/otter) für schnelles Neuinstallieren"))
                    .changed();
                let mut auto_reports = self.cfg.error_reports == Some(true);
                if ui
                    .checkbox(&mut auto_reports, t("Send error reports to the developer automatically (Sentry, EU; home folder and user name removed)", "Fehlerberichte automatisch an den Entwickler senden (Sentry, EU; persönlicher Ordner und Benutzername entfernt)"))
                    .changed()
                {
                    self.set_error_reports(auto_reports);
                }
                ui.horizontal(|ui| {
                    let cache_dir = crate::sync::cache_dir();
                    let cache_bytes: u64 = std::fs::read_dir(&cache_dir)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| m.len()))
                        .sum();
                    ui.label(
                        egui::RichText::new(tf!("Local cache: {} ({})", "Zwischenspeicher: {} ({})", human(cache_bytes), cache_dir.display()))
                            .size(11.5)
                            .color(p.muted),
                    );
                    if cache_bytes > 0 && ui.small_button(t("Clear Cache", "Zwischenspeicher leeren")).clicked() {
                        if let Ok(rd) = std::fs::read_dir(&cache_dir) {
                            for e in rd.flatten() {
                                if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                                    let _ = std::fs::remove_file(e.path());
                                }
                            }
                        }
                        self.banner = Some((true, t("Cleared local download cache.", "Zwischenspeicher geleert.").into(), Instant::now()));
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label(t("Connections per file:", "Verbindungen pro Datei:"));
                    if ui.add(egui::Slider::new(&mut self.cfg.connections, 1..=8)).changed() {
                        changed = true;
                        let _ = self.worker.cmd_tx.send(Command::UpdateConnections(self.cfg.connections));
                    }
                    ui.label(
                        egui::RichText::new(t("(4 recommended: ~80 MB/s on Tessloff; 8+ can trigger server timeouts)", "(4 empfohlen: ~80 MB/s bei Tessloff; ab 8 kann der Server abbrechen)"))
                            .size(11.5)
                            .color(p.muted),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(t("Parallel book downloads:", "Bücher gleichzeitig laden:"));
                    changed |= ui.add(egui::Slider::new(&mut self.cfg.parallel, 1..=4)).changed();
                });
                if changed {
                    let _ = self.cfg.save();
                }
            });

            ui.add_space(12.0);

            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("App Auto-Update", "App-Updates")).size(15.0).strong());
                    pill(ui, &format!("v{APP_VERSION}"), p.accent, p.accent_soft);
                });
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t("Supports GitHub Releases API or a JSON manifest {version, url, sha256, notes}.", "GitHub-Releases-API oder ein JSON-Manifest {version, url, sha256, notes}."))
                            .size(11.5)
                            .color(p.muted),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let edited = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.cfg.update_url)
                                .hint_text("https://api.github.com/repos/DonPavlov/project-otter/releases/latest")
                                .desired_width(480.0),
                        )
                        .changed();
                    if edited {
                        let _ = self.cfg.save();
                    }
                    if ui.button(t("Check Now", "Jetzt prüfen")).clicked() {
                        let _ = self.worker.cmd_tx.send(Command::CheckAppUpdate {
                            url: self.cfg.update_url.clone(),
                        });
                    }
                });
                if ui.checkbox(&mut self.cfg.auto_check_app_update, t("Automatically check for app updates on launch", "Beim Start automatisch nach App-Updates suchen")).changed() {
                    let _ = self.cfg.save();
                }
                if let Some(st) = &self.app_update_status {
                    ui.label(egui::RichText::new(st).color(p.muted));
                }
                if let Some(info) = self.app_update.clone()
                    && info.is_newer
                {
                    ui.add_space(6.0);
                    if !info.notes.trim().is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(&info.notes).size(12.0).color(p.text)).wrap());
                    }
                    let waiting = self.app_update_pending.is_some();
                    if ui
                        .add_enabled(!waiting, primary_button(p, &tf!("Update now to v{}", "Jetzt auf v{} aktualisieren", info.latest)))
                        .on_hover_text(t("Stops running transfers, installs the update and restarts Otter", "Beendet laufende Übertragungen, installiert das Update und startet Otter neu"))
                        .clicked()
                    {
                        if self.has_active_tasks() {
                            self.cancel_transfers();
                        }
                        self.tip.cancel_active();
                        self.app_update_pending = Some(info);
                    }
                    if waiting {
                        ui.label(
                            egui::RichText::new(if self.has_active_tasks() {
                                "Stopping transfers…"
                            } else {
                                "Downloading the update…"
                            })
                            .color(p.muted),
                        );
                    }
                }
                if let Some(path) = self.app_updated_path.clone() {
                    ui.add_space(6.0);
                    if ui.add(primary_button(p, t("Restart Project Otter", "Project Otter neu starten"))).clicked()
                        && let Err(e) = restart_into(&path)
                    {
                        self.push_log(LogLevel::Error, e.clone());
                        self.banner = Some((false, e, Instant::now()));
                    }
                }
            });

            ui.add_space(12.0);

            if let Some(pen) = self.pen.clone() {
                card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(t("Pen Hardware & Integrity", "Stift-Hardware & Prüfung")).size(15.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(t("Verify Kondoo CRC32", "Kondoo-CRC32 prüfen")).clicked() {
                                let _ = self.worker.cmd_tx.send(Command::VerifyKondoo { pen: pen.root.clone() });
                            }
                        });
                    });
                    ui.add_space(6.0);
                    egui::Grid::new("settings_ini_grid").num_columns(2).spacing([18.0, 4.0]).show(ui, |ui| {
                        for (k, v) in &pen.settings.values {
                            ui.label(egui::RichText::new(k).monospace().color(p.muted));
                            ui.label(egui::RichText::new(v).monospace());
                            ui.end_row();
                        }
                    });
                    if !self.verify_rows.is_empty() {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(t("Kondoo CRC32 Verification", "Kondoo-CRC32-Prüfung")).strong());
                        for (mid, title, st) in &self.verify_rows {
                            let ok = st.contains("Identical");
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(mid).monospace().color(p.muted));
                                ui.label(title);
                                ui.label(egui::RichText::new(st).color(if ok { p.success } else { p.warn }));
                            });
                        }
                    }
                });
                ui.add_space(12.0);
            }

            #[cfg(feature = "ble")]
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("Bluetooth LE (Lumi Video / Links)", "Bluetooth LE (Lumi-Videos / Links)")).size(15.0).strong());
                    pill(
                        ui,
                        &self.ble_status,
                        if self.ble_running { p.accent } else { p.muted },
                        if self.ble_running { p.accent_soft } else { p.surface_alt },
                    );
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.ble_name_filter)
                            .hint_text(t("Optional pen name filter", "Optional: Stiftname"))
                            .desired_width(220.0),
                    );
                    ui.checkbox(&mut self.ble_auto_open, t("Auto-open safe http(s) URLs", "Sichere http(s)-Links automatisch öffnen"));
                    if self.ble_running {
                        if ui.button(egui::RichText::new(t("Stop BLE", "BLE stoppen")).color(p.danger)).clicked() {
                            self.ble_running = false;
                            let _ = self.worker.cmd_tx.send(Command::StopBle);
                        }
                    } else if ui.add(primary_button(p, t("Start BLE Listener", "BLE-Empfang starten"))).clicked() {
                        self.ble_running = true;
                        let nf = if self.ble_name_filter.trim().is_empty() {
                            None
                        } else {
                            Some(self.ble_name_filter.trim().to_string())
                        };
                        let _ = self.worker.cmd_tx.send(Command::StartBle {
                            name_filter: nf,
                            auto_open: self.ble_auto_open,
                        });
                    }
                });
                if !self.ble_events.is_empty() {
                    ui.add_space(6.0);
                    for (label, url, _) in self.ble_events.iter().take(12) {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(label).size(12.0));
                            if let Some(u) = url
                                && ui.small_button(t("Open", "Öffnen")).clicked()
                            {
                                crate::ble::open_safe_url(u);
                            }
                        });
                    }
                }
            });
        });
    }
}

/// "Delete", then "Yes, Delete" / "No"; true once confirmed. Right-to-left layouts.
fn delete_buttons(ui: &mut egui::Ui, p: &Palette, confirm: &mut Option<String>, key: &str) -> bool {
    if confirm.as_deref() == Some(key) {
        if ui.small_button(t("No", "Nein")).clicked() {
            *confirm = None;
        }
        ui.small_button(egui::RichText::new(t("Yes, Delete", "Ja, löschen")).color(p.danger).strong())
            .clicked()
    } else {
        if ui.small_button(egui::RichText::new(t("Delete", "Löschen")).color(p.danger)).clicked() {
            *confirm = Some(key.to_string());
        }
        false
    }
}

/// Display name of a worker task (the English name is also its key).
fn task_title(key: &str) -> &str {
    match key {
        "Pen sync" => t("Pen sync", "Stift-Abgleich"),
        "Install" => t("Install", "Installieren"),
        "Delete book" => t("Delete book", "Buch löschen"),
        "Dismiss requested book" => t("Dismiss requested book", "Gewünschtes Buch verwerfen"),
        "Clean junk" => t("Clean junk", "Reste entfernen"),
        "Verify CRC" => t("Verify CRC", "CRC prüfen"),
        "Add music" => t("Add music", "Musik hinzufügen"),
        "Delete audio" => t("Delete audio", "Audio löschen"),
        "Import book" => t("Import book", "Buch importieren"),
        "Import files" => t("Import files", "Dateien importieren"),
        // Started by the sync and catalog code, which the CLI shares in English.
        "Checking Tessloff & Kondoo updates" => t("Checking Tessloff & Kondoo updates", "Suche Tessloff- & Kondoo-Updates"),
        "Loading unified catalog" => t("Loading unified catalog", "Lade den Gesamtkatalog"),
        "Refreshing unified catalog" => t("Refreshing unified catalog", "Aktualisiere den Gesamtkatalog"),
        other => other,
    }
}
