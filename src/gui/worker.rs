use crate::lang::tf;
use crate::api::Client;
use crate::index;
use crate::kondoo;
use crate::pen::{Book, Pen, Settings, mid5};
use crate::progress::{ChannelSink, Phase, ProgressEvent, ProgressSink};
use crate::sync::{self, FullPlan};
use crate::updater::{self, AppConfig, UpdateInfo};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookiiPenBrief {
    pub root: PathBuf,
    pub label: String,
    pub space: Option<(u64, u64)>,
}

#[derive(Debug, Clone)]
pub struct PenSnapshot {
    pub root: PathBuf,
    pub settings: Settings,
    pub space: Option<(u64, u64)>,
    pub books: Vec<Book>,
    pub tbd: Vec<String>,
    pub junk: Vec<PathBuf>,
    pub music: Vec<(PathBuf, u64)>,
    pub recordings: Vec<crate::recordings::PenRec>,
    /// Name the recordings backup files this pen under.
    pub pen_name: String,
}

#[derive(Debug, Clone)]
pub struct ServerVersions {
    pub firmware: Option<i64>,
    pub image: Option<i64>,
}

pub enum Command {
    ScanPen(Option<PathBuf>),
    /// "Search again": also retry mounting pens automount already tried.
    RetryPen,
    PollPen {
        current_root: Option<PathBuf>,
    },
    LoadCatalog {
        refresh: bool,
        with_kondoo: bool,
    },
    CheckUpdates {
        pen: PathBuf,
        no_software: bool,
        no_kondoo: bool,
    },
    RunSync {
        pen: PathBuf,
        plan: FullPlan,
        parallel: usize,
        keep_cache: bool,
    },
    InstallFromCatalog {
        pen: PathBuf,
        entries: Vec<index::Entry>,
        prefer_kondoo: Option<bool>,
        parallel: usize,
        keep_cache: bool,
    },
    DeleteBook {
        pen: PathBuf,
        book: Book,
    },
    DismissTbd {
        pen: PathBuf,
        mid: String,
    },
    CleanJunk {
        pen: PathBuf,
    },
    VerifyKondoo {
        pen: PathBuf,
    },
    AddMusic {
        pen: PathBuf,
        files: Vec<PathBuf>,
    },
    DeleteMusic {
        pen: PathBuf,
        path: PathBuf,
    },
    ImportLocalBooks {
        pen: PathBuf,
        files: Vec<PathBuf>,
    },
    ImportDropped {
        pen: PathBuf,
        music: Vec<PathBuf>,
        books: Vec<PathBuf>,
    },
    LoadCover {
        key: String,
        local_path: Option<PathBuf>,
        url: Option<String>,
    },
    CheckAppUpdate {
        url: String,
    },
    ApplyAppUpdate {
        info: UpdateInfo,
    },
    UpdateConnections(usize),
    BackupRecordings {
        pen: PathBuf,
        dir: PathBuf,
        /// Pen-relative paths ("record/REC0001.WAV").
        rels: Vec<String>,
    },
    RestoreRecordings {
        pen: PathBuf,
        dir: PathBuf,
        /// Library-relative file names.
        files: Vec<String>,
        replace: bool,
    },
    ImportRecordings {
        dir: PathBuf,
        files: Vec<PathBuf>,
    },
    #[cfg(feature = "ble")]
    StartBle {
        name_filter: Option<String>,
        auto_open: bool,
    },
    #[cfg(feature = "ble")]
    StopBle,
}

pub enum WorkerMsg {
    BookiiPensListed(Vec<BookiiPenBrief>),
    PenScanned(Result<Option<PenSnapshot>, String>),
    ServerVersions(ServerVersions),
    CatalogLoaded(Result<Vec<index::Entry>, String>),
    PlanReady(Result<FullPlan, String>),
    ActionFinished {
        title: String,
        ok: bool,
        detail: String,
        rescan_pen: bool,
    },
    /// Releases pending MID markers for a finished transfer batch.
    TransferDone(Vec<String>),
    VerifyResults(Vec<(String, String, String)>),
    CoverReady {
        key: String,
        rgba: Vec<u8>,
        size: [usize; 2],
    },
    AppUpdateChecked(Result<UpdateInfo, String>),
    AppUpdateApplied(Result<PathBuf, String>),
    Progress(ProgressEvent),
    /// The recordings backup changed on disk; reload its index.
    RecordingsChanged,
    #[cfg(feature = "ble")]
    Ble(crate::ble::BleEvent),
}

pub struct Worker {
    pub cmd_tx: tokio::sync::mpsc::UnboundedSender<Command>,
    pub msg_rx: mpsc::Receiver<WorkerMsg>,
    active_cancels: Arc<Mutex<Vec<Weak<AtomicBool>>>>,
    pub cancelled_mids: Arc<Mutex<HashSet<String>>>,
}

impl Worker {
    /// Cancels every currently active transfer/verification job without racing future jobs.
    pub fn cancel_active(&self) {
        let mut list = self.active_cancels.lock().unwrap();
        list.retain(|w| {
            if let Some(flag) = w.upgrade() {
                flag.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        });
    }

    pub fn spawn(cfg: &AppConfig, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
        let (msg_tx, msg_rx) = mpsc::channel::<WorkerMsg>();
        let active_cancels = Arc::new(Mutex::new(Vec::<Weak<AtomicBool>>::new()));
        let cancelled_mids = Arc::new(Mutex::new(HashSet::<String>::new()));
        let active_cancels_bg = active_cancels.clone();
        let mids_bg = cancelled_mids.clone();
        let initial_conns = cfg.connections;

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let mut api = Client::new(initial_conns).expect("http client");
                let cover_slots = Arc::new(tokio::sync::Semaphore::new(2));
                let mut dl_slots: (usize, Arc<tokio::sync::Semaphore>) =
                    (0, Arc::new(tokio::sync::Semaphore::new(1)));
                let mut get_dl_slots = |parallel: usize| {
                    let n = parallel.max(1);
                    if dl_slots.0 != n {
                        dl_slots = (n, Arc::new(tokio::sync::Semaphore::new(n)));
                    }
                    dl_slots.1.clone()
                };
                #[cfg(feature = "ble")]
                let mut ble_cancel: Option<Arc<AtomicBool>> = None;

                let send = |msg: WorkerMsg| {
                    let _ = msg_tx.send(msg);
                    wake();
                };

                let new_job_cancel = || -> Arc<AtomicBool> {
                    let token = Arc::new(AtomicBool::new(false));
                    let mut list = active_cancels_bg.lock().unwrap();
                    list.retain(|w| w.strong_count() > 0);
                    list.push(Arc::downgrade(&token));
                    token
                };

                while let Some(cmd) = cmd_rx.recv().await {
                    match cmd {
                        Command::UpdateConnections(c) => {
                            if let Ok(new_api) = Client::new(c) {
                                api = new_api;
                            }
                        }
                        Command::PollPen { current_root } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let api_c = api.clone();
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let all_roots = Pen::detect_all();
                                    let briefs: Vec<BookiiPenBrief> = all_roots
                                        .iter()
                                        .map(|r| {
                                            let label = Pen::open(r.clone())
                                                .ok()
                                                .and_then(|p| p.settings().ok())
                                                .and_then(|s| s.values.get("PenId").cloned())
                                                .filter(|id| !id.trim().is_empty())
                                                .map(|id| format!("BOOKii {id}"))
                                                .unwrap_or_else(|| {
                                                    r.file_name()
                                                        .map(|n| n.to_string_lossy().into_owned())
                                                        .unwrap_or_else(|| "BOOKii".into())
                                                });
                                            BookiiPenBrief {
                                                root: r.clone(),
                                                label,
                                                space: crate::pen::fs_space(r),
                                            }
                                        })
                                        .collect();
                                    let detected = current_root
                                        .as_ref()
                                        .filter(|r| all_roots.contains(r))
                                        .cloned()
                                        .or_else(|| all_roots.into_iter().next());
                                    if detected == current_root {
                                        let prob = Pen::mount_problem()
                                            .filter(|_| detected.is_none())
                                            .map(Err);
                                        return (briefs, prob);
                                    }
                                    (briefs, Some(scan_pen_blocking(detected)))
                                })
                                .await
                                .ok();
                                if let Some((briefs, maybe_snap)) = res {
                                    let _ = tx.send(WorkerMsg::BookiiPensListed(briefs));
                                    if let Some(snap) = maybe_snap {
                                        let has_pen = matches!(&snap, Ok(Some(_)));
                                        let _ = tx.send(WorkerMsg::PenScanned(snap));
                                        if has_pen {
                                            let (fw, iso) = tokio::join!(
                                                api_c.software_version("firmware"),
                                                api_c.software_version("imageiso")
                                            );
                                            let _ =
                                                tx.send(WorkerMsg::ServerVersions(ServerVersions {
                                                    firmware: fw.ok(),
                                                    image: iso.ok(),
                                                }));
                                        }
                                    }
                                    w();
                                }
                            });
                        }
                        cmd @ (Command::ScanPen(_) | Command::RetryPen) => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let api_c = api.clone();
                            let (override_path, retry) = match cmd {
                                Command::ScanPen(p) => (p, false),
                                _ => (None, true),
                            };
                            tokio::spawn(async move {
                                let snap = tokio::task::spawn_blocking(move || {
                                    // Only an explicit retry may re-mount a pen that was
                                    // tried before (or unmounted on purpose since).
                                    if retry {
                                        Pen::retry_mount();
                                    }
                                    scan_pen_blocking(override_path)
                                })
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()));
                                let has_pen = matches!(&snap, Ok(Some(_)));
                                let _ = tx.send(WorkerMsg::PenScanned(snap));
                                w();
                                if has_pen {
                                    let (fw, iso) = tokio::join!(
                                        api_c.software_version("firmware"),
                                        api_c.software_version("imageiso")
                                    );
                                    let _ = tx.send(WorkerMsg::ServerVersions(ServerVersions {
                                        firmware: fw.ok(),
                                        image: iso.ok(),
                                    }));
                                    w();
                                }
                            });
                        }
                        Command::LoadCatalog {
                            refresh,
                            with_kondoo,
                        } => {
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(
                                tx.clone(),
                                Arc::new(AtomicBool::new(false)),
                                mids_bg.clone(),
                                w.clone(),
                            );
                            tokio::spawn(async move {
                                let id = sink.start(
                                    if refresh {
                                        "Refreshing unified catalog"
                                    } else {
                                        "Loading unified catalog"
                                    },
                                    0,
                                    Phase::FetchingCatalog,
                                    Some("bookii-medienservice.de / kondoo-verlag.de".into()),
                                );
                                let res = index::build(&api_c, refresh, with_kondoo).await;
                                match res {
                                    Ok(entries) => {
                                        sink.finish(id, true, format!("{} titles", entries.len()));
                                        let _ = tx.send(WorkerMsg::CatalogLoaded(Ok(entries)));
                                    }
                                    Err(e) => {
                                        sink.finish(id, false, format!("{e:#}"));
                                        let _ = tx
                                            .send(WorkerMsg::CatalogLoaded(Err(format!("{e:#}"))));
                                    }
                                }
                                w();
                            });
                        }
                        Command::CheckUpdates {
                            pen,
                            no_software,
                            no_kondoo,
                        } => {
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(
                                tx.clone(),
                                Arc::new(AtomicBool::new(false)),
                                mids_bg.clone(),
                                w.clone(),
                            );
                            tokio::spawn(async move {
                                let res = match Pen::open(pen) {
                                    Ok(p) => sync::full_plan(
                                        &p,
                                        &api_c,
                                        no_software,
                                        no_kondoo,
                                        false,
                                        Some(sink.as_ref()),
                                    )
                                    .await
                                    .map_err(|e| format!("{e:#}")),
                                    Err(e) => Err(format!("{e:#}")),
                                };
                                let _ = tx.send(WorkerMsg::PlanReady(res));
                                w();
                            });
                        }
                        Command::RunSync {
                            pen,
                            plan,
                            parallel,
                            keep_cache,
                        } => {
                            let c_flag = new_job_cancel();
                            let batch_mids: Vec<String> = plan
                                .tess
                                .jobs
                                .iter()
                                .filter_map(|j| j.tbd_mid.as_deref().map(mid5))
                                .chain(plan.kondoo.iter().map(|(it, _)| mid5(&it.mid)))
                                .collect();
                            {
                                let mut cm = mids_bg.lock().unwrap();
                                for m in &batch_mids {
                                    cm.remove(m);
                                }
                            }
                            let slots = get_dl_slots(parallel);
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink =
                                make_sink(tx.clone(), c_flag.clone(), mids_bg.clone(), w.clone());
                            tokio::spawn(async move {
                                let _w = {
                                    let p = pen.clone();
                                    tokio::task::spawn_blocking(move || write_guard(&p)).await.ok().flatten()
                                };
                                let total = plan.total_jobs();
                                let res: Result<usize, String> = async {
                                    let p = Pen::open(pen).map_err(|e| format!("{e:#}"))?;
                                    // Tessloff and Kondoo side by side; the pen lock keeps writes one at a time.
                                    let (ok_t, ok_k) = tokio::join!(
                                        sync::run_with_slots(&p, &api_c, plan.tess.jobs, slots.clone(), keep_cache, sink.clone()),
                                        sync::run_kondoo_with_slots(&p, &api_c, plan.kondoo, slots, keep_cache, sink.clone()),
                                    );
                                    Ok(ok_t.map_err(|e| format!("{e:#}"))? + ok_k)
                                }
                                .await;
                                let _ = tx.send(WorkerMsg::TransferDone(batch_mids));
                                match res {
                                    Ok(ok) => {
                                        let was_cancelled = c_flag.load(Ordering::Relaxed);
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Pen sync".into(),
                                            ok: ok == total && !was_cancelled,
                                            detail: if was_cancelled {
                                                tf!("Cancelled ({ok}/{total} completed)", "Abgebrochen ({ok}/{total} fertig)")
                                            } else {
                                                format!("{ok}/{total} transfers finished safely")
                                            },
                                            rescan_pen: true,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Pen sync".into(),
                                            ok: false,
                                            detail: e,
                                            rescan_pen: true,
                                        });
                                    }
                                }
                                w();
                            });
                        }
                        Command::InstallFromCatalog {
                            pen,
                            entries,
                            prefer_kondoo,
                            parallel,
                            keep_cache,
                        } => {
                            let c_flag = new_job_cancel();
                            let batch_mids: Vec<String> = entries.iter().map(|e| mid5(&e.mid)).collect();
                            {
                                let mut cm = mids_bg.lock().unwrap();
                                for m in &batch_mids {
                                    cm.remove(m);
                                }
                            }
                            let slots = get_dl_slots(parallel);
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink =
                                make_sink(tx.clone(), c_flag.clone(), mids_bg.clone(), w.clone());
                            tokio::spawn(async move {
                                let _w = {
                                    let p = pen.clone();
                                    tokio::task::spawn_blocking(move || write_guard(&p)).await.ok().flatten()
                                };
                                let res: Result<(usize, usize), String> = async {
                                    let p = Pen::open(pen).map_err(|e| format!("{e:#}"))?;
                                    let mut tess = BTreeSet::new();
                                    let mut kon = vec![];
                                    for e in entries {
                                        let use_k = match prefer_kondoo {
                                            Some(true) => e.kondoo.is_some(),
                                            Some(false) => false,
                                            None => e.tessloff.is_none() && e.kondoo.is_some(),
                                        };
                                        if use_k {
                                            if let Some(k) = e.kondoo {
                                                kon.push((k, "installed from catalog".into()));
                                            }
                                        } else if e.tessloff.is_some() {
                                            tess.insert(mid5(&e.mid));
                                        } else if let Some(k) = e.kondoo {
                                            kon.push((k, "installed from Kondoo".into()));
                                        }
                                    }
                                    let plan = if tess.is_empty() {
                                        sync::Plan::default()
                                    } else {
                                        let id = sink.start(
                                            tf!("Preparing {} Tessloff title(s)", "Bereite {} Tessloff-Titel vor", tess.len()),
                                            0,
                                            Phase::CheckingSizes,
                                            Some("bookii-medienservice.de".into()),
                                        );
                                        let popts = sync::PlanOpts {
                                            software: false,
                                            force: tess.clone(),
                                            only: Some(tess),
                                            refresh: false,
                                        };
                                        let pl = sync::plan(&p, &api_c, &popts).await;
                                        match pl {
                                            Ok(pl) => {
                                                sink.finish(
                                                    id,
                                                    true,
                                                    format!("{} ready", pl.jobs.len()),
                                                );
                                                pl
                                            }
                                            Err(err) => {
                                                sink.finish(id, false, format!("{err:#}"));
                                                return Err(format!("{err:#}"));
                                            }
                                        }
                                    };
                                    let total = plan.jobs.len() + kon.len();
                                    let (ok_t, ok_k) = tokio::join!(
                                        sync::run_with_slots(&p, &api_c, plan.jobs, slots.clone(), keep_cache, sink.clone()),
                                        sync::run_kondoo_with_slots(&p, &api_c, kon, slots, keep_cache, sink.clone()),
                                    );
                                    let ok = ok_t.map_err(|e| format!("{e:#}"))? + ok_k;
                                    Ok((ok, total))
                                }
                                .await;
                                let _ = tx.send(WorkerMsg::TransferDone(batch_mids));
                                match res {
                                    Ok((ok, total)) => {
                                        let was_cancelled = c_flag.load(Ordering::Relaxed);
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Install".into(),
                                            ok: ok == total && total > 0 && !was_cancelled,
                                            detail: if was_cancelled {
                                                tf!("Cancelled ({ok}/{total} installed)", "Abgebrochen ({ok}/{total} installiert)")
                                            } else {
                                                tf!("Installed {ok}/{total} book(s)", "{ok}/{total} Buch/Bücher installiert")
                                            },
                                            rescan_pen: true,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Install".into(),
                                            ok: false,
                                            detail: e,
                                            rescan_pen: true,
                                        });
                                    }
                                }
                                w();
                            });
                        }
                        Command::DeleteBook { pen, book } => {
                            let mids_del = mids_bg.clone();
                            mids_del.lock().unwrap().insert(book.mid.clone());
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let cache = sync::cache_dir();
                                if let Ok(rd) = std::fs::read_dir(&cache) {
                                    for e in rd.flatten() {
                                        let n = e.file_name().to_string_lossy().to_string();
                                        if n.starts_with(&book.mid)
                                            || n.starts_with(&format!("kondoo_{}", book.mid))
                                        {
                                            let _ = std::fs::remove_file(e.path());
                                        }
                                    }
                                }
                                let res = {
                                    let _guard = sync::PEN_COMMIT_LOCK
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    mids_del.lock().unwrap().insert(book.mid.clone());
                                    Pen::open(pen).and_then(|p| p.delete_book(&book))
                                };
                                let _ = tx.send(WorkerMsg::ActionFinished {
                                    title: "Delete book".into(),
                                    ok: res.is_ok(),
                                    detail: match res {
                                        Ok(()) => format!(
                                            "Removed {} {} (interrupted any active download)",
                                            book.mid,
                                            book.title()
                                        ),
                                        Err(e) => format!("{e:#}"),
                                    },
                                    rescan_pen: true,
                                });
                                w();
                            });
                        }
                        Command::DismissTbd { pen, mid } => {
                            mids_bg.lock().unwrap().insert(mid.clone());
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let res = Pen::open(pen).and_then(|p| {
                                    let _lock = crate::pen::write_lock(&p.root);
                                    p.remove_from_tbd(&mid)
                                });
                                let _ = tx.send(WorkerMsg::ActionFinished {
                                    title: "Dismiss requested book".into(),
                                    ok: res.is_ok(),
                                    detail: match res {
                                        Ok(()) => tf!("Removed {mid} from TBD.TXT", "{mid} aus TBD.TXT entfernt"),
                                        Err(e) => format!("{e:#}"),
                                    },
                                    rescan_pen: true,
                                });
                                w();
                            });
                        }
                        Command::CleanJunk { pen } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let _lock = crate::pen::write_lock(&pen);
                                let res = Pen::open(pen).and_then(|p| {
                                    let junk = p.junk_files();
                                    let n = junk.len();
                                    for j in junk {
                                        std::fs::remove_file(j)?;
                                    }
                                    Ok(n)
                                });
                                let _ = tx.send(WorkerMsg::ActionFinished {
                                    title: "Clean junk".into(),
                                    ok: res.is_ok(),
                                    detail: match res {
                                        Ok(n) => tf!("Removed {n} junk file(s)", "{n} Reste entfernt"),
                                        Err(e) => format!("{e:#}"),
                                    },
                                    rescan_pen: true,
                                });
                                w();
                            });
                        }
                        Command::VerifyKondoo { pen } => {
                            let c_flag = new_job_cancel();
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(tx.clone(), c_flag, mids_bg.clone(), w.clone());
                            tokio::spawn(async move {
                                let res = async {
                                    let p = Pen::open(pen)?;
                                    let books = p.books()?;
                                    let items = kondoo::catalog(&api_c, false).await?;
                                    let mut rows = vec![];
                                    for it in items {
                                        if sink.is_cancelled() {
                                            break;
                                        }
                                        if books.iter().any(|b| b.mid == it.mid) {
                                            let p_c = p.clone();
                                            let it_c = it.clone();
                                            let s_c = sink.clone();
                                            let st = tokio::task::spawn_blocking(move || {
                                                kondoo::status(
                                                    &p_c,
                                                    &it_c,
                                                    true,
                                                    Some(s_c.as_ref()),
                                                )
                                            })
                                            .await??;
                                            rows.push((
                                                it.mid,
                                                it.title,
                                                st.unwrap_or_else(|| "Identical (CRC32 OK)".into()),
                                            ));
                                        }
                                    }
                                    anyhow::Ok(rows)
                                }
                                .await;
                                match res {
                                    Ok(rows) => {
                                        let _ = tx.send(WorkerMsg::VerifyResults(rows));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Verify CRC".into(),
                                            ok: false,
                                            detail: format!("{e:#}"),
                                            rescan_pen: false,
                                        });
                                    }
                                }
                                w();
                            });
                        }
                        Command::AddMusic { pen, files } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(
                                tx.clone(),
                                Arc::new(AtomicBool::new(false)),
                                mids_bg.clone(),
                                w.clone(),
                            );
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let _lock = crate::pen::write_lock(&pen);
                                let id = sink.start(
                                    tf!("Copying {} audio file(s) to pen", "Kopiere {} Audiodatei(en) auf den Stift", files.len()),
                                    files.len() as u64,
                                    Phase::WritingToPen,
                                    None,
                                );
                                let res = Pen::open(pen).and_then(|p| {
                                    let mut n = 0;
                                    for f in &files {
                                        p.add_music(f)?;
                                        n += 1;
                                        sink.inc(id, 1);
                                    }
                                    Ok(n)
                                });
                                match res {
                                    Ok(n) => {
                                        sink.finish(id, true, tf!("Added {n} track(s)", "{n} Titel hinzugefügt"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Add music".into(),
                                            ok: true,
                                            detail: tf!("Copied {n} audio file(s) to mp3/", "{n} Audiodatei(en) nach mp3/ kopiert"),
                                            rescan_pen: true,
                                        });
                                    }
                                    Err(e) => {
                                        sink.finish(id, false, format!("{e:#}"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Add music".into(),
                                            ok: false,
                                            detail: format!("{e:#}"),
                                            rescan_pen: true,
                                        });
                                    }
                                }
                                w();
                            });
                        }
                        Command::DeleteMusic { pen, path } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let _lock = crate::pen::write_lock(&pen);
                                let res = Pen::open(pen).and_then(|p| p.delete_music(&path));
                                let _ = tx.send(WorkerMsg::ActionFinished {
                                    title: "Delete audio".into(),
                                    ok: res.is_ok(),
                                    detail: match res {
                                        Ok(()) => format!(
                                            "Deleted {}",
                                            path.file_name().unwrap_or_default().to_string_lossy()
                                        ),
                                        Err(e) => format!("{e:#}"),
                                    },
                                    rescan_pen: true,
                                });
                                w();
                            });
                        }
                        Command::ImportLocalBooks { pen, files } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(
                                tx.clone(),
                                Arc::new(AtomicBool::new(false)),
                                mids_bg.clone(),
                                w.clone(),
                            );
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let _lock = crate::pen::write_lock(&pen);
                                let id = sink.start(
                                    tf!("Importing {} local file(s) to pen", "Importiere {} Datei(en) auf den Stift", files.len()),
                                    files.len() as u64,
                                    Phase::WritingToPen,
                                    None,
                                );
                                let res = Pen::open(pen).and_then(|p| {
                                    let mut total = 0;
                                    for f in &files {
                                        total += p.import_local_book(f)?.len();
                                        sink.inc(id, 1);
                                    }
                                    Ok(total)
                                });
                                match res {
                                    Ok(n) => {
                                        sink.finish(id, true, tf!("Imported {n} file(s)", "{n} Datei(en) importiert"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Import book".into(),
                                            ok: true,
                                            detail: tf!("Imported {n} book file(s) into book/", "{n} Buchdatei(en) nach book/ importiert"),
                                            rescan_pen: true,
                                        });
                                    }
                                    Err(e) => {
                                        sink.finish(id, false, format!("{e:#}"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Import book".into(),
                                            ok: false,
                                            detail: format!("{e:#}"),
                                            rescan_pen: true,
                                        });
                                    }
                                }
                                w();
                            });
                        }
                        Command::ImportDropped { pen, music, books } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(
                                tx.clone(),
                                Arc::new(AtomicBool::new(false)),
                                mids_bg.clone(),
                                w.clone(),
                            );
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let _lock = crate::pen::write_lock(&pen);
                                let total_items = (music.len() + books.len()) as u64;
                                let id = sink.start(
                                    tf!("Importing {total_items} dropped file(s) to pen", "Importiere {total_items} abgelegte Datei(en) auf den Stift"),
                                    total_items,
                                    Phase::WritingToPen,
                                    None,
                                );
                                let res = Pen::open(pen).and_then(|p| {
                                    let mut n_music = 0usize;
                                    let mut n_books = 0usize;
                                    for f in &music {
                                        p.add_music(f)?;
                                        n_music += 1;
                                        sink.inc(id, 1);
                                    }
                                    for f in &books {
                                        n_books += p.import_local_book(f)?.len();
                                        sink.inc(id, 1);
                                    }
                                    Ok((n_music, n_books))
                                });
                                match res {
                                    Ok((m, b)) => {
                                        sink.finish(
                                            id,
                                            true,
                                            tf!("Imported {b} book file(s), {m} track(s)", "{b} Buchdatei(en), {m} Musiktitel importiert"),
                                        );
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Import files".into(),
                                            ok: true,
                                            detail: format!(
                                                "Copied {b} book file(s) and {m} audio track(s)"
                                            ),
                                            rescan_pen: true,
                                        });
                                    }
                                    Err(e) => {
                                        sink.finish(id, false, format!("{e:#}"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Import files".into(),
                                            ok: false,
                                            detail: format!("{e:#}"),
                                            rescan_pen: true,
                                        });
                                    }
                                }
                                w();
                            });
                        }
                        Command::LoadCover {
                            key,
                            local_path,
                            url,
                        } => {
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let slots = cover_slots.clone();
                            tokio::spawn(async move {
                                // The local cache comes first: reading the pen means slow USB
                                // I/O, and the server means a download, on every start.
                                let cached = cover_cache_path(&key);
                                let (bytes, fresh) = if let Some(b) =
                                    std::fs::read(&cached).ok().filter(|b| !b.is_empty())
                                {
                                    (Some(b), false)
                                } else if let Some(lp) = local_path.filter(|p| p.is_file()) {
                                    (std::fs::read(lp).ok(), true)
                                } else if let Some(u) = url {
                                    // At most two cover downloads at once, gentle on the servers.
                                    let _slot = slots.acquire().await;
                                    (api_c.get_bytes(&u).await.ok(), true)
                                } else {
                                    (None, false)
                                };
                                let Some(bytes) = bytes else { return };
                                let decoded = tokio::task::spawn_blocking(move || {
                                    let img = image::load_from_memory(&bytes).ok()?;
                                    // Cache only what decodes, never an error page; write via a
                                    // temporary file so an interrupted write leaves nothing behind.
                                    if fresh {
                                        let tmp = cached.with_extension("png.part");
                                        if std::fs::write(&tmp, &bytes).is_ok() {
                                            let _ = std::fs::rename(&tmp, &cached);
                                        }
                                    }
                                    let thumb = img.thumbnail(224, 224).to_rgba8();
                                    let size = [thumb.width() as usize, thumb.height() as usize];
                                    Some((thumb.into_raw(), size))
                                })
                                .await
                                .ok()
                                .flatten();
                                if let Some((rgba, size)) = decoded {
                                    let _ = tx.send(WorkerMsg::CoverReady { key, rgba, size });
                                    w();
                                }
                            });
                        }
                        Command::BackupRecordings { pen, dir, rels } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(tx.clone(), Arc::new(AtomicBool::new(false)), mids_bg.clone(), w.clone());
                            tokio::task::spawn_blocking(move || {
                                let res = (|| -> anyhow::Result<String> {
                                    let pen = Pen::open(pen)?;
                                    let name = crate::recordings::pen_name(&pen);
                                    let pick: Vec<_> = crate::recordings::scan_pen(&pen)
                                        .into_iter()
                                        .filter(|r| rels.contains(&r.rel))
                                        .collect();
                                    let mut lib = crate::recordings::Library::open(&dir)?;
                                    Ok(lib.backup(&name, &pick, sink.as_ref())?.summary("backed up"))
                                })();
                                send_recordings_result(&tx, "Back up recordings", res, false);
                                w();
                            });
                        }
                        Command::RestoreRecordings { pen, dir, files, replace } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(tx.clone(), Arc::new(AtomicBool::new(false)), mids_bg.clone(), w.clone());
                            tokio::task::spawn_blocking(move || {
                                let _w = write_guard(&pen);
                                let res = (|| -> anyhow::Result<String> {
                                    let pen = Pen::open(pen)?;
                                    let lib = crate::recordings::Library::open(&dir)?;
                                    let pick: Vec<_> = lib
                                        .entries()
                                        .iter()
                                        .filter(|e| files.contains(&e.file))
                                        .cloned()
                                        .collect();
                                    Ok(lib.restore(&pen, &pick, replace, sink.as_ref())?.summary("restored"))
                                })();
                                send_recordings_result(&tx, "Restore recordings", res, true);
                                w();
                            });
                        }
                        Command::ImportRecordings { dir, files } => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::task::spawn_blocking(move || {
                                let res = crate::recordings::Library::open(&dir)
                                    .and_then(|mut lib| lib.import(&files))
                                    .map(|o| o.summary("imported"));
                                send_recordings_result(&tx, "Import recordings", res, false);
                                w();
                            });
                        }
                        Command::CheckAppUpdate { url } => {
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::spawn(async move {
                                let res = updater::check(&api_c, &url)
                                    .await
                                    .map_err(|e| format!("{e:#}"));
                                let _ = tx.send(WorkerMsg::AppUpdateChecked(res));
                                w();
                            });
                        }
                        Command::ApplyAppUpdate { info } => {
                            let c_flag = new_job_cancel();
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink = make_sink(tx.clone(), c_flag, mids_bg.clone(), w.clone());
                            tokio::spawn(async move {
                                let res = updater::apply(&api_c, &info, sink.as_ref())
                                    .await
                                    .map_err(|e| format!("{e:#}"));
                                let _ = tx.send(WorkerMsg::AppUpdateApplied(res));
                                w();
                            });
                        }
                        #[cfg(feature = "ble")]
                        Command::StartBle {
                            name_filter,
                            auto_open,
                        } => {
                            if let Some(prev) = ble_cancel.take() {
                                prev.store(true, Ordering::Relaxed);
                            }
                            let c = Arc::new(AtomicBool::new(false));
                            ble_cancel = Some(c.clone());
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::spawn(async move {
                                let res =
                                    crate::ble::listen_events(name_filter, auto_open, c, |ev| {
                                        let _ = tx.send(WorkerMsg::Ble(ev));
                                        w();
                                    })
                                    .await;
                                if let Err(e) = res {
                                    let _ = tx.send(WorkerMsg::Ble(crate::ble::BleEvent::Error(
                                        format!("{e:#}"),
                                    )));
                                    w();
                                }
                            });
                        }
                        #[cfg(feature = "ble")]
                        Command::StopBle => {
                            if let Some(prev) = ble_cancel.take() {
                                prev.store(true, Ordering::Relaxed);
                            }
                            send(WorkerMsg::Ble(crate::ble::BleEvent::Disconnected));
                        }
                    }
                }
            });
        });

        Self {
            cmd_tx,
            msg_rx,
            active_cancels,
            cancelled_mids,
        }
    }
}

fn make_sink(
    tx: mpsc::Sender<WorkerMsg>,
    cancel: Arc<AtomicBool>,
    cancelled_mids: Arc<Mutex<HashSet<String>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Arc<dyn ProgressSink> {
    let (ptx, prx) = mpsc::channel::<ProgressEvent>();
    let tx_fwd = tx.clone();
    let wake_fwd = wake.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = prx.recv() {
            if tx_fwd.send(WorkerMsg::Progress(ev)).is_err() {
                break;
            }
            wake_fwd();
        }
    });
    Arc::new(ChannelSink::new(ptx, cancel, cancelled_mids, Some(wake)))
}

/// Keeps the pen writable while a job writes to it (idle pens stay read-only).
fn write_guard(pen: &std::path::Path) -> Option<crate::pen::WriteGuard> {
    match Pen::write_guard(pen) {
        Ok(g) => Some(g),
        Err(e) => {
            crate::diag::warn(format!("could not make the pen writable: {e}"));
            None
        }
    }
}

fn send_recordings_result(tx: &mpsc::Sender<WorkerMsg>, title: &str, res: anyhow::Result<String>, rescan_pen: bool) {
    let (ok, detail) = match res {
        Ok(s) => (true, s),
        Err(e) => (false, format!("{e:#}")),
    };
    let _ = tx.send(WorkerMsg::ActionFinished { title: title.into(), ok, detail, rescan_pen });
    let _ = tx.send(WorkerMsg::RecordingsChanged);
}

/// Where a book's cover is cached, keyed by MID: `<cache>/otter/covers/<mid>.png`.
pub fn cover_cache_path(key: &str) -> PathBuf {
    let dir = sync::cache_dir().join("covers");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("{key}.png"))
}

fn scan_pen_blocking(override_path: Option<PathBuf>) -> Result<Option<PenSnapshot>, String> {
    let pen = match override_path {
        Some(p) => Pen::open(p).map_err(|e| format!("{e:#}"))?,
        None => {
            let mut all = Pen::detect_all();
            if all.is_empty() {
                return match Pen::mount_problem() {
                    Some(p) => Err(p),
                    None => Ok(None),
                };
            }
            Pen::open(all.remove(0)).map_err(|e| format!("{e:#}"))?
        }
    };
    let settings = pen.settings().map_err(|e| format!("{e:#}"))?;
    let books = pen.books().map_err(|e| format!("{e:#}"))?;
    let space = pen.space();
    let tbd = pen.tbd();
    let junk = pen.junk_files();
    let music = pen
        .music()
        .into_iter()
        .map(|p| {
            let len = p.metadata().map(|m| m.len()).unwrap_or(0);
            (p, len)
        })
        .collect();
    let recordings = crate::recordings::scan_pen(&pen);
    let pen_name = crate::recordings::pen_name(&pen);
    crate::tiptoi::record_known_pen(crate::tiptoi::KnownPen {
        kind: crate::tiptoi::PenKind::Bookii,
        id: pen_name.clone(),
        label: format!("BOOKii {pen_name}"),
        firmware: settings
            .values
            .get("firmwareVersion")
            .cloned()
            .unwrap_or_default(),
        build: settings
            .values
            .get("ImageVersion")
            .cloned()
            .unwrap_or_default(),
        language: settings.values.get("Language").cloned().unwrap_or_default(),
        rev: crate::tiptoi::PenRev::Unknown,
        last_seen: chrono::Local::now().to_rfc3339(),
        last_backup: None,
    });
    Ok(Some(PenSnapshot {
        root: pen.root,
        settings,
        space,
        books,
        tbd,
        junk,
        music,
        recordings,
        pen_name,
    }))
}
