mod api;
#[cfg(feature = "ble")]
mod ble;
mod checksum;
mod diag;
#[cfg(feature = "gui")]
mod gui;
mod index;
mod kondoo;
mod netcache;
mod paths;
mod pen;
mod pipeline;
mod progress;
mod recordings;
mod lang;
mod report;
mod search;
mod sync;
mod tiptoi;
mod tiptoi_cli;
#[cfg(test)]
mod testserver;
mod updater;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use pen::{Pen, human, mid5};
use progress::{CliSink, ProgressSink};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

/// Project Otter, an unofficial manager for optical reading pens (BOOKii and tiptoi): GUI + CLI for books
/// and titles, firmware updates, Bluetooth links, and self-updates.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Mount point of the pen (default: auto-detect).
    #[arg(long, global = true)]
    pen: Option<PathBuf>,
    /// Connections per file (4 recommended; 8+ can trigger Tessloff server timeouts).
    #[arg(short = 'c', long, global = true)]
    connections: Option<usize>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Launch the desktop GUI (default when no subcommand is given).
    #[cfg(feature = "gui")]
    Gui,
    /// Pen settings, versions, storage.
    Info,
    /// Books (and music) on the pen.
    List {
        /// Also list music in mp3/.
        #[arg(long)]
        music: bool,
    },
    /// Show what `sync` would do.
    Check {
        #[command(flatten)]
        o: SyncOpts,
    },
    /// Fetch everything the pen asked for, book updates, missing files, firmware/image.
    Sync {
        #[command(flatten)]
        o: SyncOpts,
        /// Only show the plan.
        #[arg(long, short = 'n')]
        dry_run: bool,
    },
    /// Combined catalog of both sources; filter with a search text.
    Catalog {
        query: Vec<String>,
        /// Ask Tessloff and Kondoo now instead of using the 24 h cache.
        #[arg(long)]
        refresh: bool,
        /// Only Kondoo books.
        #[arg(long)]
        kondoo: bool,
    },
    /// Put books on the pen by MID; `kondoo` adds every Kondoo book.
    Add {
        #[arg(required = true)]
        mids: Vec<String>,
        /// Use this source even if the other has the book.
        #[arg(long, value_parser = ["tessloff", "kondoo"])]
        from: Option<String>,
        #[arg(short = 'j', long, default_value_t = 2)]
        parallel: usize,
        #[arg(long)]
        keep_cache: bool,
    },
    /// Delete books from the pen.
    Remove {
        #[arg(required = true)]
        mids: Vec<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Delete macOS/Windows junk (._*, .DS_Store, Thumbs.db, stale .part) from book/.
    Clean {
        #[arg(short, long)]
        yes: bool,
    },
    /// Compare pen files with Kondoo's zips byte for byte (CRC; reads every .kii).
    Verify,
    /// Back up the pen's own recordings (record/, diyrecord/) and restore them.
    Recordings {
        #[command(subcommand)]
        action: RecAction,
        /// Backup folder (default: the one set in the GUI, else Documents/Otter Recordings).
        #[arg(long, global = true)]
        dir: Option<PathBuf>,
    },
    /// tiptoi pens: titles, updates, backup (a separate store from BOOKii).
    Tiptoi {
        #[command(subcommand)]
        action: tiptoi_cli::TipAction,
    },
    /// Check for or apply an update to this `otter` binary.
    SelfUpdate {
        /// Release API or JSON manifest URL (overrides saved config).
        #[arg(long)]
        url: Option<String>,
        /// Only check, do not install.
        #[arg(long)]
        check: bool,
    },
    /// Connect via Bluetooth and open videos/links the pen sends.
    #[cfg(feature = "ble")]
    Listen {
        /// Part of the pen's Bluetooth name, if several are around.
        #[arg(long)]
        name: Option<String>,
        /// Print URLs only.
        #[arg(long)]
        no_open: bool,
    },
}

#[derive(Subcommand)]
enum RecAction {
    /// Recordings on the pen and in the backup, and which are not backed up yet.
    List,
    /// Copy recordings that are not backed up yet into the backup folder.
    Backup,
    /// Copy recordings from the backup back onto the pen (all missing ones, or those named).
    Restore {
        /// Library file names (as `list` shows them); default: every recording missing on the pen.
        files: Vec<String>,
        /// Overwrite a different file that has the same name on the pen.
        #[arg(long)]
        replace: bool,
    },
    /// Add audio files from anywhere (e.g. an old backup) to the backup folder.
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
}

#[derive(clap::Args, Clone)]
struct SyncOpts {
    /// Skip firmware and pen image updates.
    #[arg(long)]
    no_software: bool,
    /// Skip Kondoo.
    #[arg(long)]
    no_kondoo: bool,
    /// Parallel downloads.
    #[arg(short = 'j', long, default_value_t = 2)]
    parallel: usize,
    /// Keep downloaded files in ~/.cache/otter.
    #[arg(long)]
    keep_cache: bool,
    /// Ask Tessloff and Kondoo now instead of using today's cached listings.
    #[arg(long)]
    refresh: bool,
}

fn open_pen(p: &Option<PathBuf>) -> Result<Pen> {
    match p {
        Some(p) => match Pen::open(p.clone()) {
            Ok(pen) => Ok(pen),
            Err(e) if tiptoi::is_tiptoi_root(p) => {
                bail!("{e}\nhint: {} is a tiptoi pen — use `otter --pen {} tiptoi <cmd>` or launch `otter`", p.display(), p.display());
            }
            Err(e) => Err(e),
        },
        None => match Pen::detect() {
            Ok(pen) => Ok(pen),
            Err(e) => {
                let tips = tiptoi::TiptoiPen::detect_all();
                if let Some(tp) = tips.first() {
                    bail!("{e}\nhint: tiptoi pen {} is connected — use `otter tiptoi ...` or launch `otter`", tp.display_name());
                }
                Err(e)
            }
        },
    }
}

#[cfg(all(windows, feature = "gui"))]
fn detach_explorer_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, max_count: u32) -> u32;
        fn FreeConsole() -> i32;
        fn SetStdHandle(which: u32, handle: *mut core::ffi::c_void) -> i32;
    }
    let mut pids = [0u32; 2];
    let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 2) };
    if count == 1 {
        unsafe { FreeConsole() };
        // The std handles still name the closed console; starting any program (the
        // restart after an update, Explorer, links) would fail on them.
        for which in [-10i32, -11, -12] {
            unsafe { SetStdHandle(which as u32, std::ptr::null_mut()) };
        }
    }
}

/// A message box, since a double-clicked exe has no console to show errors in.
#[cfg(all(windows, feature = "gui"))]
fn error_box(text: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (text, caption) = (wide(text), wide("Project Otter"));
    // MB_OK | MB_ICONERROR
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), 0x10) };
}

fn confirm(q: &str) -> bool {
    use std::io::Write;
    print!("{q} [y/N] ");
    std::io::stdout().flush().ok();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).ok();
    matches!(s.trim(), "y" | "Y" | "j" | "J" | "yes")
}

fn print_full(p: &sync::FullPlan) {
    sync::print_plan(&p.tess);
    if !p.kondoo.is_empty() {
        println!("Kondoo:");
        for (it, why) in &p.kondoo {
            println!(
                "  {:<45} {:>10}  {why}",
                format!("{} {}", it.mid, it.title),
                human(it.zip_len)
            );
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // The previous exe, renamed aside by a self-update (Windows cannot replace a running exe).
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
    }
    // Before any thread or runtime starts, so they all report to the same hub.
    let _sentry = report::init(updater::AppConfig::load().error_reports);

    #[cfg(feature = "gui")]
    if matches!(cli.cmd, None | Some(Cmd::Gui)) {
        #[cfg(windows)]
        detach_explorer_console();
        diag::init("gui");
        let res = gui::run(cli.pen, cli.connections);
        if let Err(e) = &res {
            diag::error(format!("GUI exited with error: {e:#}"));
            #[cfg(windows)]
            error_box(&format!(
                "Project Otter could not start.\n\n{e:#}\n\nDetails are in {}",
                diag::path().display()
            ));
        }
        return res;
    }

    #[cfg(not(feature = "gui"))]
    let Some(cmd) = cli.cmd else {
        bail!("built without GUI feature; pass a subcommand (see --help)");
    };

    #[cfg(feature = "gui")]
    let cmd = cli.cmd.unwrap();

    // Like other command-line tools, end quietly when the output pipe closes
    // (`otter list | head`) instead of panicking on the failed write.
    #[cfg(unix)]
    // SAFETY: only resets SIGPIPE to its default action; no handler is installed.
    unsafe {
        let _ = nix::sys::signal::signal(nix::sys::signal::Signal::SIGPIPE, nix::sys::signal::SigHandler::SigDfl);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    diag::init("cli");
    let res = rt.block_on(run_cli(cli.pen, cli.connections.unwrap_or(4), cmd));
    // Leave the pen read-only, so it can be unplugged right away.
    Pen::settle();
    if let Err(e) = &res {
        diag::error(format!("command failed: {e:#}"));
        // Sent only when the user agreed to automatic reports (in the GUI).
        if report::consent() {
            let args: Vec<String> = std::env::args().skip(1).collect();
            report::send(report::Report {
                title: format!("CLI: {e}"),
                markdown: report::redact(&format!(
                    "## What happened\nCommand `otter {}` failed:\n\n```\n{e:#}\n```\n\n## System\n{}",
                    args.join(" "),
                    report::system_info()
                )),
                log: report::log_attachment(),
                screenshot_png: None,
                manual: false,
            });
        }
    }
    res
}

async fn run_cli(pen_arg: Option<PathBuf>, connections: usize, cmd: Cmd) -> Result<()> {
    let api = api::Client::new(connections)?;
    let sink: Arc<dyn ProgressSink> = Arc::new(CliSink::new());
    match cmd {
        #[cfg(feature = "gui")]
        Cmd::Gui => unreachable!(),
        Cmd::Tiptoi { action } => tiptoi_cli::run(pen_arg, action).await?,
        Cmd::Info => {
            let pen = open_pen(&pen_arg)?;
            let s = pen.settings()?;
            println!("Pen:       {}", pen.root.display());
            for (k, v) in &s.values {
                println!("  {k:<16} {v}");
            }
            if let Some((total, free)) = pen.space() {
                println!("Storage:   {} free of {}", human(free), human(total));
            }
            let books = pen.books()?;
            println!("Books:     {}", books.len());
            let tbd = pen.tbd();
            if !tbd.is_empty() {
                println!("Requested: {} (run `otter sync`)", tbd.join(", "));
            }
            let version = |kind: &'static str| {
                let api = &api;
                async move {
                    netcache::daily(&format!("software_{kind}"), false, || api.software_version(kind)).await
                }
            };
            match tokio::join!(version("firmware"), version("imageiso")) {
                (Ok(f), Ok(i)) => println!(
                    "Server:    firmware {f} (pen {}), image {i} (pen {})",
                    s.int("firmwareVersion").unwrap_or(0),
                    s.int("ImageVersion").unwrap_or(0)
                ),
                _ => println!("Server:    unreachable"),
            }
        }
        Cmd::List { music } => {
            let pen = open_pen(&pen_arg)?;
            let books = pen.books()?;
            println!(
                "{:<6} {:<4} {:<45} {:<26} {:>4} {:>10}  status",
                "MID", "lang", "title", "publisher", "ver", "size"
            );
            for b in &books {
                let mut st = vec![];
                if b.kii_len.is_none() {
                    st.push("no .kii")
                }
                if !b.has_png {
                    st.push("no cover")
                }
                if !b.has_txt {
                    st.push("no .txt")
                }
                println!(
                    "{:<6} {:<4} {:<45.45} {:<26.26} {:>4} {:>10}  {}",
                    b.mid,
                    b.area,
                    b.title(),
                    b.meta.get("Publisher").map(|s| s.as_str()).unwrap_or(""),
                    b.version().map(|v| v.to_string()).unwrap_or_default(),
                    b.kii_len.map(human).unwrap_or_default(),
                    st.join(", ")
                );
            }
            let total: u64 = books.iter().filter_map(|b| b.kii_len).sum();
            println!("{} books, {}", books.len(), human(total));
            if music {
                for m in pen.music() {
                    println!("♪ {}", m.strip_prefix(&pen.root).unwrap_or(&m).display());
                }
            }
        }
        Cmd::Check { o } => {
            let pen = open_pen(&pen_arg)?;
            print_full(&sync::full_plan(&pen, &api, o.no_software, o.no_kondoo, o.refresh, None).await?);
        }
        Cmd::Sync { o, dry_run } => {
            let pen = open_pen(&pen_arg)?;
            let p = sync::full_plan(&pen, &api, o.no_software, o.no_kondoo, o.refresh, None).await?;
            print_full(&p);
            if dry_run || p.total_jobs() == 0 {
                return Ok(());
            }
            let _w = Pen::write_guard(&pen.root).map_err(anyhow::Error::msg)?;
            let n = p.total_jobs();
            let (ok_t, ok_k) = tokio::join!(
                sync::run(&pen, &api, p.tess.jobs, o.parallel, o.keep_cache, sink.clone()),
                sync::run_kondoo(&pen, &api, p.kondoo, o.parallel, o.keep_cache, sink.clone()),
            );
            let ok = ok_t? + ok_k;
            println!(
                "{ok}/{n} done. Wait for the pen to finish before unplugging (or `sync` the disk)."
            );
            if ok < n {
                std::process::exit(1);
            }
        }
        Cmd::Catalog {
            query,
            refresh,
            kondoo,
        } => {
            let q = query.join(" ");
            let on_pen: BTreeSet<String> = open_pen(&pen_arg)
                .and_then(|p| p.books())
                .map(|b| b.into_iter().map(|b| b.mid).collect())
                .unwrap_or_default();
            let idx = index::build(&api, refresh, true).await?;
            let mut n = 0;
            for e in idx.iter().filter(|e| {
                (q.is_empty() || index::matches(e, &q)) && (!kondoo || e.kondoo.is_some())
            }) {
                let ver = e
                    .tessloff
                    .as_ref()
                    .map(|(_, v)| format!("v{v}"))
                    .unwrap_or_default();
                println!(
                    "{} {:<6} {:<46.46} {:<24.24} {:<10.10} {:<16} {}",
                    if on_pen.contains(&e.mid) { "●" } else { " " },
                    e.mid,
                    e.title,
                    e.publisher,
                    e.kind,
                    e.sources(),
                    ver
                );
                n += 1;
            }
            println!("{n} entries (● = on pen)");
        }
        Cmd::Add {
            mids,
            from,
            parallel,
            keep_cache,
        } => {
            let pen = open_pen(&pen_arg)?;
            let _w = Pen::write_guard(&pen.root).map_err(anyhow::Error::msg)?;
            let idx = index::build(&api, false, true).await?;
            let wanted: Vec<String> = if mids.iter().any(|m| m == "kondoo") {
                idx.iter()
                    .filter(|e| e.kondoo.is_some())
                    .map(|e| e.mid.clone())
                    .collect()
            } else {
                mids.iter().map(|m| mid5(m)).collect()
            };
            let mut tess = BTreeSet::new();
            let mut kon = vec![];
            for m in &wanted {
                let Some(e) = idx.iter().find(|e| &e.mid == m) else {
                    eprintln!("{m}: not in catalog (see `otter catalog`)");
                    continue;
                };
                let use_kondoo = match from.as_deref() {
                    Some("kondoo") => true,
                    Some(_) => false,
                    None => e.tessloff.is_none() || mids.iter().any(|m| m == "kondoo"),
                };
                if use_kondoo {
                    match &e.kondoo {
                        Some(k) => kon.push((k.clone(), "added".to_string())),
                        None => eprintln!("{m}: Kondoo has no file for it"),
                    }
                } else if e.tessloff.is_some() {
                    tess.insert(m.clone());
                } else {
                    eprintln!("{m}: Tessloff has no file for it");
                }
            }
            let popts = sync::PlanOpts {
                software: false,
                force: tess.clone(),
                only: Some(tess),
                refresh: false,
            };
            let plan = if popts.force.is_empty() {
                sync::Plan::default()
            } else {
                sync::plan(&pen, &api, &popts).await?
            };
            print_full(&sync::FullPlan {
                tess: plan.clone(),
                kondoo: kon.clone(),
            });
            let (ok_t, ok_k) = tokio::join!(
                sync::run(&pen, &api, plan.jobs, parallel, keep_cache, sink.clone()),
                sync::run_kondoo(&pen, &api, kon, parallel, keep_cache, sink.clone()),
            );
            let ok = ok_t? + ok_k;
            println!("{ok} book(s) added.");
        }
        Cmd::Remove { mids, yes } => {
            let pen = open_pen(&pen_arg)?;
            let _w = Pen::write_guard(&pen.root).map_err(anyhow::Error::msg)?;
            let want: BTreeSet<String> = mids.iter().map(|m| mid5(m)).collect();
            let books: Vec<_> = pen
                .books()?
                .into_iter()
                .filter(|b| want.contains(&b.mid))
                .collect();
            if books.is_empty() {
                bail!("none of these MIDs are on the pen");
            }
            for b in &books {
                println!(
                    "  {} {} ({})",
                    b.mid,
                    b.title(),
                    b.kii_len.map(human).unwrap_or_default()
                );
            }
            if yes || confirm("Delete these from the pen?") {
                for b in &books {
                    pen.delete_book(b)?;
                }
                println!("deleted {}", books.len());
            }
        }
        Cmd::Clean { yes } => {
            let pen = open_pen(&pen_arg)?;
            let _w = Pen::write_guard(&pen.root).map_err(anyhow::Error::msg)?;
            let junk = pen.junk_files();
            if junk.is_empty() {
                println!("nothing to clean");
                return Ok(());
            }
            for j in &junk {
                println!("  {}", j.display());
            }
            if yes || confirm("Delete these files?") {
                for j in &junk {
                    std::fs::remove_file(j)?;
                }
            }
        }
        Cmd::Verify => {
            let pen = open_pen(&pen_arg)?;
            let books = pen.books()?;
            for it in kondoo::catalog(&api, false).await? {
                if books.iter().any(|b| b.mid == it.mid) {
                    let st = kondoo::status(&pen, &it, true, Some(sink.as_ref()))?;
                    println!(
                        "{} {:<40} {}",
                        it.mid,
                        it.title,
                        st.unwrap_or_else(|| "identical to Kondoo".into())
                    );
                }
            }
        }
        Cmd::Recordings { action, dir } => {
            let dir = dir.unwrap_or_else(|| updater::AppConfig::load().recordings_dir());
            let mut lib = recordings::Library::open(&dir)?;
            match action {
                RecAction::Import { files } => {
                    let out = lib.import(&files)?;
                    println!("{} (in {})", out.summary("imported"), dir.display());
                }
                action => {
                    let pen = open_pen(&pen_arg)?;
                    let name = recordings::pen_name(&pen);
                    let recs = recordings::scan_pen(&pen);
                    match action {
                        RecAction::List => {
                            println!("Pen {name}: {} recording(s)", recs.len());
                            for r in &recs {
                                let mark = if lib.has(&name, r) { "backed up" } else { "NEW" };
                                println!("  {:<40} {:>10}  {mark}", r.rel, pen::human(r.size));
                            }
                            let gone = recordings::gone(lib.entries(), &name, &recs);
                            if !gone.is_empty() {
                                println!("No longer on the pen ({}), restore with `otter recordings restore`:", gone.len());
                                for e in gone {
                                    println!("  {:<40} {:>10}  {}", e.rel, pen::human(e.size), e.file);
                                }
                            }
                            println!("Backup {}: {} recording(s)", dir.display(), lib.entries().len());
                            for e in lib.entries() {
                                println!("  {:<40} {:>10}  from {} {}", e.file, pen::human(e.size), e.pen, e.rel);
                            }
                        }
                        RecAction::Backup => {
                            let new: Vec<_> = lib.missing(&name, &recs).into_iter().cloned().collect();
                            if new.is_empty() {
                                println!("all {} recording(s) are backed up in {}", recs.len(), dir.display());
                            } else {
                                let out = lib.backup(&name, &new, &progress::CliSink::new())?;
                                println!("{} (in {})", out.summary("backed up"), dir.display());
                            }
                        }
                        RecAction::Restore { files, replace } => {
                            let on_pen: BTreeSet<&str> = recs.iter().map(|r| r.rel.as_str()).collect();
                            let pick: Vec<_> = lib
                                .entries()
                                .iter()
                                .filter(|e| {
                                    if files.is_empty() {
                                        !on_pen.contains(e.rel.as_str())
                                    } else {
                                        files.iter().any(|f| f == &e.file)
                                    }
                                })
                                .cloned()
                                .collect();
                            if pick.is_empty() {
                                println!("nothing to restore");
                            } else {
                                let _w = Pen::write_guard(&pen.root).map_err(anyhow::Error::msg)?;
                                let out = lib.restore(&pen, &pick, replace, &progress::CliSink::new())?;
                                println!("{}", out.summary("restored"));
                            }
                        }
                        RecAction::Import { .. } => unreachable!(),
                    }
                }
            }
        }
        Cmd::SelfUpdate { url, check } => {
            let cfg = updater::AppConfig::load();
            let u = url.unwrap_or(cfg.update_url);
            let info = updater::check(&api, &u).await?;
            println!("Current: v{}, Latest: v{}", info.current, info.latest);
            if !info.is_newer {
                println!("Already up to date.");
                return Ok(());
            }
            if !info.notes.trim().is_empty() {
                println!("{}", info.notes.trim());
            }
            if check {
                println!("Download URL: {}", info.download_url);
                return Ok(());
            }
            let exe = updater::apply(&api, &info, sink.as_ref()).await?;
            println!("Updated {} to v{}.", exe.display(), info.latest);
        }
        #[cfg(feature = "ble")]
        Cmd::Listen { name, no_open } => ble::listen(name, !no_open).await?,
    }
    Ok(())
}
