//! `otter tiptoi ...`: CLI for tiptoi pens.

use crate::pen::human;
use crate::progress::{CliSink, Phase, ProgressSink};
use std::sync::Arc;
use crate::tiptoi::{self, Catalog, FirmwareStatus, Product, TiptoiPen};
use anyhow::{Result, bail};
use clap::Subcommand;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum TipAction {
    /// Connected tiptoi pens (pick one with the global --pen <serial|mountpoint>).
    Pens,
    /// Serial, hardware revision, firmware, language and storage of the pen.
    Info,
    /// Titles on the pen, with update status.
    List,
    /// The tiptoi catalog; filter with a search text or --category.
    Catalog {
        query: Vec<String>,
        /// Filter by category (e.g. CREATE, Puzzles, Learning).
        #[arg(long)]
        category: Option<String>,
        /// Ask the server now instead of using the 24 h cache.
        #[arg(long)]
        refresh: bool,
    },
    /// Put titles on the pen, by catalog id or exact/partial name.
    Add {
        #[arg(required = true)]
        titles: Vec<String>,
    },
    /// Import local .gme files onto the pen.
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Delete titles from the pen, by file name, catalog id or name.
    Remove {
        #[arg(required = true)]
        titles: Vec<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Update every outdated title on the pen.
    Update,
    /// Read every title on the pen and list the damaged ones (cut off, changed or no title file).
    Check {
        /// Download damaged titles again from the catalog.
        #[arg(long)]
        redownload: bool,
        /// Delete damaged titles (with --redownload: only those not in the catalog).
        #[arg(long)]
        delete: bool,
    },
    /// Remove OS index/trash clutter and leftover .part files from the pen.
    Clean {
        #[arg(short, long)]
        yes: bool,
    },
    /// Copy the whole pen into a backup folder (unchanged files deduplicated).
    Backup {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Put titles from a backup folder back on the pen.
    Restore {
        backup: PathBuf,
        /// Overwrite titles already present on the pen.
        #[arg(long)]
        replace: bool,
    },
    /// Firmware status of the pen (and optionally stage a verified compatible update).
    Firmware {
        /// Download, verify checksum, and stage the update file on the pen.
        #[arg(long)]
        install: bool,
    },
    /// Unmount the pen so it can be unplugged safely.
    Eject,
}

fn resolve<'a>(cat: &'a Catalog, t: &str) -> Result<&'a Product> {
    let lower = t.to_lowercase();
    let stem = lower.strip_suffix(".gme").unwrap_or(&lower);
    if let Some(p) = cat.products.iter().find(|p| p.name.to_lowercase() == stem) {
        return Ok(p);
    }
    if let Ok(id) = t.parse::<u32>()
        && let Some(p) = cat.by_unique_id(id)
    {
        return Ok(p);
    }
    let hits = cat.search(t);
    match hits.len() {
        0 => bail!("no tiptoi title matches '{t}' (see `otter tiptoi catalog`)"),
        1 => Ok(hits[0]),
        n => bail!(
            "'{t}' matches {n} titles: {}",
            hits.iter()
                .take(8)
                .map(|p| format!("{} ({})", p.name, p.id))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Several downloads at once, one verified write at a time (see `tiptoi::install_many`).
async fn install_all(
    client: &reqwest::Client,
    pen: &TiptoiPen,
    todo: Vec<Product>,
    cat: &Catalog,
    sink: &Arc<dyn ProgressSink>,
) -> Result<()> {
    for p in &todo {
        if p.is_create() && !pen.log.rev.supports_create() {
            eprintln!(
                "note: '{}' is a CREATE title, and {} ({}) has no microphone.",
                p.name,
                pen.display_name(),
                pen.log.rev.label()
            );
        }
    }
    let out = tiptoi::install_many(client, pen, cat, todo, None, PARALLEL, sink.clone()).await;
    for k in &out.done {
        println!("installed {k}");
    }
    for (k, e) in &out.failed {
        eprintln!("failed {k}: {e}");
    }
    if !out.failed.is_empty() {
        bail!("{} title(s) failed", out.failed.len());
    }
    Ok(())
}

/// Titles downloaded at once; the pen is written one title at a time anyway.
const PARALLEL: usize = 3;

pub async fn run(pen_arg: Option<PathBuf>, action: TipAction) -> Result<()> {
    let want = pen_arg.as_ref().map(|p| p.to_string_lossy().into_owned());
    let client = crate::api::Client::new(1)?.http;
    let shared: Arc<dyn ProgressSink> = Arc::new(CliSink::new());
    let sink: &dyn ProgressSink = shared.as_ref();
    let pen = || {
        let p = TiptoiPen::select(want.as_deref())?;
        tiptoi::record_tiptoi_seen(&p, None);
        Ok::<_, anyhow::Error>(p)
    };
    match action {
        TipAction::Pens => {
            let all = TiptoiPen::detect_all();
            if all.is_empty() {
                println!("no tiptoi pen connected");
            }
            for p in all {
                tiptoi::record_tiptoi_seen(&p, None);
                println!(
                    "{:<10} {:<8} {:<8} {:<24} {}",
                    p.log.serial,
                    p.log.language,
                    p.log.firmware,
                    p.log.rev.label(),
                    p.root.display()
                );
            }
        }
        TipAction::Info => {
            let p = pen()?;
            println!("Pen:       {}", p.root.display());
            println!("Serial:    {}", p.log.serial);
            println!("Revision:  {}", p.log.rev.label());
            println!("Firmware:  {}", p.log.firmware);
            println!("Language:  {}", p.log.language);
            println!("Build:     {}", p.log.build);
            println!("CREATE:    {}", if p.log.rev.supports_create() { "supported" } else { "not supported" });
            if let Some((total, free)) = p.space() {
                println!("Storage:   {} free of {}", human(free), human(total));
            }
            println!("Titles:    {}", p.installed().len());
            let junk = p.junk_files();
            if !junk.is_empty() {
                let bytes: u64 = junk.iter().map(|(_, s)| *s).sum();
                println!("Junk:      {} item(s), {} (`otter tiptoi clean`)", junk.len(), human(bytes));
            }
        }
        TipAction::List => {
            let p = pen()?;
            let cat = tiptoi::load_catalog(&client, false).await.ok();
            for i in p.installed() {
                let known = cat.as_ref().and_then(|c| c.match_installed(&i));
                let status = match (&cat, known) {
                    (None, _) => "",
                    (_, None) => "not in catalog",
                    (Some(c), Some(_)) if i.outdated(c) => "update available",
                    _ => "up to date",
                };
                println!(
                    "{:>6}  {:<10} {:>9}  {:<40} {status}",
                    i.id().map(|x| x.to_string()).unwrap_or_default(),
                    i.date().unwrap_or("?"),
                    human(i.size),
                    i.file
                );
            }
        }
        TipAction::Catalog {
            query,
            category,
            refresh,
        } => {
            let cat = tiptoi::load_catalog(&client, refresh).await?;
            let q = query.join(" ");
            let list: Vec<&Product> = cat
                .search(&q)
                .into_iter()
                .filter(|p| {
                    category.as_deref().is_none_or(|c| {
                        p.category()
                            .to_lowercase()
                            .contains(&c.to_lowercase())
                    })
                })
                .collect();
            for p in &list {
                println!(
                    "{:>6}  {}  {:<24} {}",
                    p.id,
                    p.version,
                    p.category(),
                    p.name
                );
            }
            println!("{} title(s)", list.len());
        }
        TipAction::Add { titles } => {
            let p = pen()?;
            let cat = tiptoi::load_catalog(&client, false).await?;
            let todo: Vec<&Product> = titles
                .iter()
                .map(|t| resolve(&cat, t))
                .collect::<Result<_>>()?;
            install_all(&client, &p, todo.into_iter().cloned().collect(), &cat, &shared).await?;
        }
        TipAction::Import { files } => {
            let p = pen()?;
            for src in files {
                let name = src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("title.gme")
                    .to_string();
                let tid = sink.start(format!("Importing {name}"), 0, Phase::WritingToPen, None);
                p.import_local_gme(&src, sink, tid)?;
                sink.finish(tid, true, format!("imported {name}"));
                println!("imported {name}");
            }
        }
        TipAction::Remove { titles, yes } => {
            let p = pen()?;
            let installed = p.installed();
            let mut files = Vec::new();
            for t in &titles {
                let hit = installed.iter().find(|i| {
                    i.file.eq_ignore_ascii_case(t)
                        || i.file.eq_ignore_ascii_case(&format!("{t}.gme"))
                        || i.id().is_some_and(|id| id.to_string() == *t)
                });
                match hit {
                    Some(i) => files.push(i.file.clone()),
                    None => bail!("'{t}' is not on the pen"),
                }
            }
            if !yes {
                bail!("would delete {}; pass --yes to confirm", files.join(", "));
            }
            for f in files {
                p.delete(&f)?;
                println!("deleted {f}");
            }
        }
        TipAction::Update => {
            let p = pen()?;
            let cat = tiptoi::load_catalog(&client, true).await?;
            let mut todo: Vec<&Product> = p
                .installed()
                .iter()
                .filter(|i| i.outdated(&cat))
                .filter_map(|i| cat.match_installed(i))
                .collect();
            todo.sort_by(|a, b| a.name.cmp(&b.name));
            todo.dedup_by(|a, b| a.name == b.name);
            if todo.is_empty() {
                println!("everything is up to date");
            }
            install_all(&client, &p, todo.into_iter().cloned().collect(), &cat, &shared).await?;
        }
        TipAction::Check { redownload, delete } => {
            let p = pen()?;
            let tid = sink.start("Checking titles", 0, Phase::Verifying, None);
            let damaged = p.check_titles(sink, tid)?;
            sink.finish(tid, true, format!("{} damaged", damaged.len()));
            if damaged.is_empty() {
                println!("all {} title(s) are fine", p.installed().len());
                return Ok(());
            }
            for (file, d) in &damaged {
                println!("damaged  {file}  ({})", d.describe());
            }
            let cat = if redownload { Some(tiptoi::load_catalog(&client, false).await?) } else { None };
            let mut left = 0;
            let mut again = Vec::new();
            for (file, _) in &damaged {
                let inst = p.installed().into_iter().find(|i| &i.file == file);
                let known = cat.as_ref().zip(inst.as_ref()).and_then(|(c, i)| c.match_installed(i));
                if let Some(k) = known {
                    again.push(k.clone());
                } else if delete {
                    p.delete(file)?;
                    println!("deleted {file}");
                } else {
                    left += 1;
                }
            }
            if let Some(c) = &cat
                && !again.is_empty()
            {
                install_all(&client, &p, again, c, &shared).await?;
            }
            if left > 0 {
                println!(
                    "{left} damaged title(s) left; --redownload gets them from the catalog, --delete removes them"
                );
            }
        }
        TipAction::Clean { yes } => {
            let p = pen()?;
            let junk = p.junk_files();
            if junk.is_empty() {
                println!("pen is clean");
                return Ok(());
            }
            let bytes: u64 = junk.iter().map(|(_, s)| *s).sum();
            for (path, sz) in &junk {
                println!("  {} ({})", path.display(), human(*sz));
            }
            if !yes {
                bail!("would remove {} item(s) ({}); pass --yes to confirm", junk.len(), human(bytes));
            }
            let (count, freed) = p.clean_junk()?;
            println!("removed {count} item(s), freed {}", human(freed));
        }
        TipAction::Backup { dir } => {
            let p = pen()?;
            let root = dir.unwrap_or_else(tiptoi::default_backup_root);
            let tid = sink.start(format!("Backing up {}", p.display_name()), 0, Phase::WritingToPen, None);
            let dest = tiptoi::backup_with_progress(&p, &root, sink, tid)?;
            sink.finish(tid, true, format!("backup saved to {}", dest.display()));
            println!("backup: {}", dest.display());
        }
        TipAction::Restore { backup, replace } => {
            let p = pen()?;
            let tid = sink.start(format!("Restoring to {}", p.display_name()), 0, Phase::WritingToPen, None);
            let done = tiptoi::restore_with_progress(&p, &backup, replace, sink, tid)?;
            sink.finish(tid, true, format!("restored {} title(s)", done.len()));
            println!("restored {} title(s)", done.len());
            if !done.is_empty() {
                println!("restored: {}", done.join(", "));
            }
        }
        TipAction::Firmware { install: do_install } => {
            let p = pen()?;
            let cat = tiptoi::load_catalog(&client, false).await?;
            println!("Pen firmware:     {} ({})", p.log.firmware, p.log.rev.label());
            match p.firmware_status(cat.firmware.as_ref()) {
                FirmwareStatus::UpToDate { pen_fw } => {
                    println!("Catalog firmware: {pen_fw} (up to date)");
                }
                FirmwareStatus::UpdateAvailable {
                    new_fw,
                    target_file,
                    ..
                } => {
                    println!("Catalog firmware: {new_fw} -> {target_file}");
                    if do_install {
                        let fw = cat.firmware.as_ref().unwrap();
                        let tid = sink.start(
                            format!("Staging firmware {new_fw}"),
                            0,
                            Phase::Connecting,
                            Some("cdn.ravensburger.de".into()),
                        );
                        let written = p.stage_firmware(&client, fw, sink, tid).await?;
                        sink.finish(tid, true, format!("staged {written} on pen"));
                        println!("staged {written}");
                    } else {
                        println!("run `otter tiptoi firmware --install` to stage it");
                    }
                }
                FirmwareStatus::DifferentGeneration {
                    pen_fw,
                    catalog_fw,
                    pen_rev,
                } => {
                    println!(
                        "Catalog firmware: {catalog_fw} (not compatible with {} / {pen_fw}; not offered)",
                        pen_rev.label()
                    );
                }
                FirmwareStatus::Unknown => println!("Catalog firmware: unknown"),
            }
        }
        TipAction::Eject => {
            pen()?.eject()?;
            println!("ejected; safe to unplug");
        }
    }
    Ok(())
}
