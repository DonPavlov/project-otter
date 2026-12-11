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

#[derive(Debug, Clone)]
pub struct PenSnapshot {
    pub root: PathBuf,
    pub settings: Settings,
    pub space: Option<(u64, u64)>,
    pub books: Vec<Book>,
    pub tbd: Vec<String>,
    pub junk: Vec<PathBuf>,
    pub music: Vec<(PathBuf, u64)>,
    pub recordings: Vec<(String, PathBuf, u64)>,
}

#[derive(Debug, Clone)]
pub struct ServerVersions {
    pub firmware: Option<i64>,
    pub image: Option<i64>,
}

pub enum Command {
    ScanPen(Option<PathBuf>),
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
    CreateIssue {
        title: String,
        body: String,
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
    VerifyResults(Vec<(String, String, String)>),
    CoverReady {
        key: String,
        rgba: Vec<u8>,
        size: [usize; 2],
    },
    AppUpdateChecked(Result<UpdateInfo, String>),
    AppUpdateApplied(Result<PathBuf, String>),
    IssueCreated(Result<String, String>),
    Progress(ProgressEvent),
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
                                    let detected = Pen::detect_all().into_iter().next();
                                    if detected == current_root {
                                        // Still no pen: surface a mount failure if one happened.
                                        return Pen::mount_problem()
                                            .filter(|_| detected.is_none())
                                            .map(Err);
                                    }
                                    Some(scan_pen_blocking(detected))
                                })
                                .await
                                .ok()
                                .flatten();
                                if let Some(snap) = res {
                                    let has_pen = matches!(&snap, Ok(Some(_)));
                                    let _ = tx.send(WorkerMsg::PenScanned(snap));
                                    w();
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
                                        w();
                                    }
                                }
                            });
                        }
                        Command::ScanPen(override_path) => {
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let api_c = api.clone();
                            tokio::spawn(async move {
                                let snap = tokio::task::spawn_blocking(move || {
                                    if override_path.is_none() {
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
                            {
                                let mut cm = mids_bg.lock().unwrap();
                                for j in &plan.tess.jobs {
                                    if let Some(m) = &j.tbd_mid {
                                        cm.remove(m);
                                    }
                                }
                                for (it, _) in &plan.kondoo {
                                    cm.remove(&it.mid);
                                }
                            }
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink =
                                make_sink(tx.clone(), c_flag.clone(), mids_bg.clone(), w.clone());
                            tokio::spawn(async move {
                                let total = plan.total_jobs();
                                let res: Result<usize, String> = async {
                                    let p = Pen::open(pen).map_err(|e| format!("{e:#}"))?;
                                    let ok_t = sync::run(
                                        &p,
                                        &api_c,
                                        plan.tess.jobs,
                                        parallel,
                                        keep_cache,
                                        sink.clone(),
                                    )
                                    .await
                                    .map_err(|e| format!("{e:#}"))?;
                                    let ok_k = sync::run_kondoo(
                                        &p,
                                        &api_c,
                                        plan.kondoo,
                                        keep_cache,
                                        sink.clone(),
                                    )
                                    .await;
                                    Ok(ok_t + ok_k)
                                }
                                .await;
                                match res {
                                    Ok(ok) => {
                                        let was_cancelled = c_flag.load(Ordering::Relaxed);
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Pen sync".into(),
                                            ok: ok == total && !was_cancelled,
                                            detail: if was_cancelled {
                                                format!("Cancelled ({ok}/{total} completed)")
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
                            {
                                let mut cm = mids_bg.lock().unwrap();
                                for e in &entries {
                                    cm.remove(&e.mid);
                                }
                            }
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            let sink =
                                make_sink(tx.clone(), c_flag.clone(), mids_bg.clone(), w.clone());
                            tokio::spawn(async move {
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
                                            format!("Preparing {} Tessloff title(s)", tess.len()),
                                            0,
                                            Phase::CheckingSizes,
                                            Some("bookii-medienservice.de".into()),
                                        );
                                        let popts = sync::PlanOpts {
                                            software: false,
                                            force: tess.clone(),
                                            only: Some(tess),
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
                                    let ok = sync::run(
                                        &p,
                                        &api_c,
                                        plan.jobs,
                                        parallel,
                                        keep_cache,
                                        sink.clone(),
                                    )
                                    .await
                                    .map_err(|e| format!("{e:#}"))?
                                        + sync::run_kondoo(
                                            &p,
                                            &api_c,
                                            kon,
                                            keep_cache,
                                            sink.clone(),
                                        )
                                        .await;
                                    Ok((ok, total))
                                }
                                .await;
                                match res {
                                    Ok((ok, total)) => {
                                        let was_cancelled = c_flag.load(Ordering::Relaxed);
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Install".into(),
                                            ok: ok == total && total > 0 && !was_cancelled,
                                            detail: if was_cancelled {
                                                format!("Cancelled ({ok}/{total} installed)")
                                            } else {
                                                format!("Installed {ok}/{total} book(s)")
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
                                let res = Pen::open(pen).and_then(|p| p.remove_from_tbd(&mid));
                                let _ = tx.send(WorkerMsg::ActionFinished {
                                    title: "Dismiss requested book".into(),
                                    ok: res.is_ok(),
                                    detail: match res {
                                        Ok(()) => format!("Removed {mid} from TBD.TXT"),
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
                                        Ok(n) => format!("Removed {n} junk file(s)"),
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
                                    let items = kondoo::catalog(&api_c).await?;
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
                                let id = sink.start(
                                    format!("Copying {} audio file(s) to pen", files.len()),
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
                                        sink.finish(id, true, format!("Added {n} track(s)"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Add music".into(),
                                            ok: true,
                                            detail: format!("Copied {n} audio file(s) to mp3/"),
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
                                let id = sink.start(
                                    format!("Importing {} local file(s) to pen", files.len()),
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
                                        sink.finish(id, true, format!("Imported {n} file(s)"));
                                        let _ = tx.send(WorkerMsg::ActionFinished {
                                            title: "Import book".into(),
                                            ok: true,
                                            detail: format!("Imported {n} book file(s) into book/"),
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
                                let total_items = (music.len() + books.len()) as u64;
                                let id = sink.start(
                                    format!("Importing {total_items} dropped file(s) to pen"),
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
                                            format!("Imported {b} book file(s), {m} track(s)"),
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
                            tokio::spawn(async move {
                                let cover_cache = sync::cache_dir().join("covers");
                                let _ = std::fs::create_dir_all(&cover_cache);
                                let cached = cover_cache.join(format!("{key}.png"));
                                let bytes = if let Some(lp) = local_path.filter(|p| p.is_file()) {
                                    std::fs::read(lp).ok()
                                } else if cached.is_file() {
                                    std::fs::read(&cached).ok()
                                } else if let Some(u) = url {
                                    match api_c.get_bytes(&u).await {
                                        Ok(b) => {
                                            let _ = std::fs::write(&cached, &b);
                                            Some(b)
                                        }
                                        Err(_) => None,
                                    }
                                } else {
                                    None
                                };
                                let Some(bytes) = bytes else { return };
                                let decoded = tokio::task::spawn_blocking(move || {
                                    let img = image::load_from_memory(&bytes).ok()?;
                                    let thumb = img.thumbnail(140, 180).to_rgba8();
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
                        Command::CreateIssue { title, body } => {
                            let api_c = api.clone();
                            let tx = msg_tx.clone();
                            let w = wake.clone();
                            tokio::spawn(async move {
                                let res = crate::report::create_issue(&api_c, &title, &body)
                                    .await
                                    .map_err(|e| format!("{e:#}"));
                                let _ = tx.send(WorkerMsg::IssueCreated(res));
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
    let recordings = pen.recordings();
    Ok(Some(PenSnapshot {
        root: pen.root,
        settings,
        space,
        books,
        tbd,
        junk,
        music,
        recordings,
    }))
}
