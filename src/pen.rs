//! Pen storage layout (observed on the device, needed for interoperability):
//!   configure/settings.ini  key=value lines, NUL padded, CRLF
//!   configure/TBD.TXT       "MID=nnnn" lines the pen writes for unknown books it was tapped on
//!   configure/LOG.TXT       "MID=nnnn" lines of clicked books (statistics)
//!   configure/firmwareV<n>.bin, imageisoV<n>.iso  update images the pen installs itself
//!   book/<MID5>_<area>.{kii,png,txt}
//!   mp3/                    music files

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Pen {
    pub root: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct Settings {
    pub values: BTreeMap<String, String>,
}

impl Settings {
    pub fn int(&self, key: &str) -> Option<i64> {
        self.values.get(key)?.trim().parse().ok()
    }
}

#[derive(Debug, Default, Clone)]
pub struct Book {
    pub mid: String,
    pub area: String,
    pub base: PathBuf,
    pub meta: BTreeMap<String, String>,
    pub kii_len: Option<u64>,
    pub kii_mtime: Option<std::time::SystemTime>,
    pub has_png: bool,
    pub has_txt: bool,
}

impl Book {
    pub fn title(&self) -> &str {
        self.meta.get("Name").map(|s| s.as_str()).unwrap_or("?")
    }
    pub fn version(&self) -> Option<i64> {
        self.meta.get("Book Version")?.trim().parse().ok()
    }
    pub fn path(&self, ext: &str) -> PathBuf {
        self.base.with_extension(ext)
    }
}

/// Keeps pens read-only while idle and writable only while Otter writes, so a pen pulled out
/// is never left marked dirty (Windows would ask to repair it). Linux: udisks, and pens that
/// are plugged in but not mounted get mounted. macOS: diskutil, for pens Finder mounted.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod automount {
    use std::collections::HashSet;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;

    pub struct Mount {
        pub node: String,
        pub mp: PathBuf,
        pub ro: bool,
    }

    /// Attached devices already tried (node#diskseq), and the last mount failure.
    static TRIED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    static PROBLEM: Mutex<Option<String>> = Mutex::new(None);
    /// A repair done while mounting, to tell the user once.
    static REPAIRED: Mutex<Option<String>> = Mutex::new(None);
    /// Volumes never to fsck (macOS nodes of tiptoi pens). A repair turns the pen's
    /// unreferenced firmware clusters into FSCK*.REC files and drops its lowercase label.
    #[cfg(target_os = "macos")]
    static NO_FSCK: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    /// Set in tests and smoke runs so real pens are never mounted, adopted or repaired.
    fn disabled() -> bool {
        std::env::var_os("OTTER_NO_AUTOMOUNT").is_some() || super::fake_mounts().is_some()
    }

    #[cfg(target_os = "linux")]
    fn is_tiptoi_dev(dev: &str) -> bool {
        ["device/vendor", "../device/vendor"].iter().any(|v| {
            fs::read_to_string(format!("/sys/class/block/{dev}/{v}"))
                .is_ok_and(|s| s.trim().eq_ignore_ascii_case("Tiptoi"))
        })
    }

    /// Keeps automount off a pen the user just ejected, until it is plugged in again.
    #[cfg(target_os = "linux")]
    pub fn mark_ejected(node: &str) {
        if let Some(seq) = diskseq_of(node.trim_start_matches("/dev/")) {
            TRIED.lock().unwrap().get_or_insert_with(HashSet::new).insert(format!("{node}#{}", seq.trim()));
        }
    }

    pub fn take_repair_note() -> Option<String> {
        REPAIRED.lock().unwrap().take()
    }

    /// Marker for a pen partition Otter mounted itself, per plug-in (diskseq),
    /// shared by every Otter process (GUI and CLI). Only these are switched
    /// between read-only and writable; a pen mounted by the user is left alone.
    #[cfg(target_os = "linux")]
    fn diskseq_of(dev: &str) -> Option<String> {
        fs::read_to_string(format!("/sys/class/block/{dev}/diskseq"))
            .or_else(|_| fs::read_to_string(format!("/sys/class/block/{dev}/../diskseq")))
            .ok()
    }

    #[cfg(target_os = "linux")]
    fn owned_marker(node: &str) -> Option<std::path::PathBuf> {
        let dev = node.trim_start_matches("/dev/");
        let seq = diskseq_of(dev)?;
        let dir = otter_run_dir();
        fs::create_dir_all(&dir).ok()?;
        Some(dir.join(format!("owned-{dev}-{}", seq.trim())))
    }

    #[cfg(target_os = "linux")]
    fn mark_owned(node: &str) {
        if let Some(m) = owned_marker(node) {
            let _ = fs::write(m, b"");
        }
    }

    #[cfg(target_os = "linux")]
    fn owned(node: &str) -> bool {
        owned_marker(node).is_some_and(|m| m.exists())
    }

    /// macOS: every mounted pen is Otter's to switch (Finder mounts them writable).
    #[cfg(target_os = "macos")]
    fn owned(node: &str) -> bool {
        mounts().iter().any(|m| m.node == node && is_pen(&m.mp))
    }

    #[cfg(target_os = "macos")]
    fn mark_owned(_node: &str) {}

    #[cfg(target_os = "macos")]
    fn is_pen(mp: &std::path::Path) -> bool {
        super::find_ci(&super::find_ci(mp, "configure"), "settings.ini").is_file()
            || crate::tiptoi::is_tiptoi_root(mp)
    }

    #[cfg(target_os = "linux")]
    pub fn mounts() -> Vec<Mount> {
        let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        text.lines()
            .filter_map(|l| {
                let mut it = l.split(' ');
                let node = it.next()?.to_string();
                let mp = PathBuf::from(super::unescape_mount(it.next()?));
                let _fs = it.next()?;
                let ro = it.next()?.split(',').any(|o| o == "ro");
                Some(Mount { node, mp, ro })
            })
            .collect()
    }

    #[cfg(target_os = "macos")]
    pub fn mounts() -> Vec<Mount> {
        std::process::Command::new("/sbin/mount")
            .output()
            .map(|o| parse_mac_mounts(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }

    /// `mount` on macOS: "/dev/disk4s1 on /Volumes/PEN NAME (msdos, local, read-only, ...)".
    #[cfg(any(target_os = "macos", test))]
    pub fn parse_mac_mounts(text: &str) -> Vec<Mount> {
        text.lines()
            .filter_map(|l| {
                let (node, rest) = l.split_once(" on ")?;
                let (mp, opts) = rest.rsplit_once(" (")?;
                let ro = opts.trim_end_matches(')').split(", ").any(|o| o == "read-only");
                Some(Mount { node: node.to_string(), mp: PathBuf::from(mp), ro })
            })
            .collect()
    }

    struct Writers {
        active: usize,
        last_release: Option<std::time::Instant>,
    }
    static WRITERS: Mutex<Writers> = Mutex::new(Writers { active: 0, last_release: None });

    /// The device mount holding `path`.
    pub fn mount_of(path: &std::path::Path) -> Option<Mount> {
        mounts()
            .into_iter()
            .filter(|m| m.node.starts_with("/dev/") && path.starts_with(&m.mp))
            .max_by_key(|m| m.mp.as_os_str().len())
    }

    #[cfg(target_os = "linux")]
    fn udisks(args: &[&str]) -> Result<(), String> {
        let o = std::process::Command::new("udisksctl")
            .args(args)
            .output()
            .map_err(|e| format!("could not run udisksctl ({e})"))?;
        if o.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
        }
    }

    #[cfg(target_os = "linux")]
    fn unmount_once(node: &str) -> Result<(), String> {
        udisks(&["unmount", "--no-user-interaction", "-b", node])
    }

    #[cfg(target_os = "linux")]
    fn mount(node: &str, read_only: bool) -> Result<(), String> {
        let mut args = vec!["mount", "--no-user-interaction"];
        if read_only {
            args.extend(["-o", "ro"]);
        }
        args.extend(["-b", node]);
        udisks(&args)
    }

    #[cfg(target_os = "macos")]
    fn diskutil(args: &[&str]) -> Result<(), String> {
        let o = std::process::Command::new("/usr/sbin/diskutil")
            .args(args)
            .output()
            .map_err(|e| format!("could not run diskutil ({e})"))?;
        if o.status.success() {
            Ok(())
        } else {
            let err = String::from_utf8_lossy(&o.stderr);
            let out = String::from_utf8_lossy(&o.stdout);
            Err(if err.trim().is_empty() { out } else { err }.trim().to_string())
        }
    }

    #[cfg(target_os = "macos")]
    fn unmount_once(node: &str) -> Result<(), String> {
        diskutil(&["unmount", node])
    }

    #[cfg(target_os = "macos")]
    fn mount(node: &str, read_only: bool) -> Result<(), String> {
        if read_only {
            diskutil(&["mount", "readOnly", node])
        } else {
            diskutil(&["mount", node])
        }
    }

    /// Checks an unmounted pen volume ("/dev/disk4s1") and repairs it when damaged.
    #[cfg(target_os = "macos")]
    pub fn check_and_repair(node: &str) -> Result<Option<String>, String> {
        if NO_FSCK.lock().unwrap().get_or_insert_with(HashSet::new).contains(node) {
            crate::diag::info(format!("{node} is a tiptoi pen; not checking its filesystem"));
            return Ok(None);
        }
        if diskutil(&["verifyVolume", node]).is_ok() {
            return Ok(None);
        }
        crate::diag::warn(format!("filesystem on {node} is damaged; repairing"));
        diskutil(&["repairVolume", node])
            .map_err(|e| format!("the filesystem on {node} could not be repaired: {e}"))?;
        crate::diag::info(format!("filesystem on {node} repaired"));
        Ok(Some(
            "The pen's filesystem was damaged (an earlier write was cut off) and has been repaired."
                .to_string(),
        ))
    }

    /// Unmounts, retrying while busy (a cover or folder still being read).
    fn unmount(node: &str) -> Result<(), String> {
        let mut last = String::new();
        for _ in 0..5 {
            match unmount_once(node) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last = e;
                    std::thread::sleep(std::time::Duration::from_millis(400));
                }
            }
        }
        Err(format!("could not unmount {node}: {last}"))
    }

    /// Takes over a pen the desktop mounted writable: such a volume stays marked dirty
    /// until it is unmounted, so Windows asks for a repair after it. Unmount (clears the
    /// flag), check, and mount it read-only like Otter's own mounts.
    fn adopt(node: &str, dev: &str) {
        let _lock = mount_lock();
        if writing() {
            return;
        }
        crate::diag::info(format!("{node} was mounted writable by the desktop; switching it to read-only"));
        if let Err(e) = unmount(node) {
            crate::diag::warn(e);
            return;
        }
        match check_and_repair(dev) {
            Ok(Some(note)) => *REPAIRED.lock().unwrap() = Some(note),
            Ok(None) => {}
            Err(e) => crate::diag::warn(format!("filesystem check of {node} failed: {e}")),
        }
        match mount(node, true) {
            Ok(()) => mark_owned(node),
            Err(e) => crate::diag::warn(format!("could not mount {node} read-only: {e}")),
        }
    }

    fn remount(node: &str, read_only: bool) -> Result<(), String> {
        unmount(node)?;
        mount(node, read_only)?;
        crate::diag::info(format!(
            "{node} mounted {}",
            if read_only { "read-only (safe to unplug)" } else { "writable" }
        ));
        Ok(())
    }

    fn otter_run_dir() -> std::path::PathBuf {
        dirs::runtime_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("otter")
    }

    /// Held by every Otter process while it decides on or changes a pen's mount, so a
    /// writer cannot slip in between an idle check and the switch to read-only.
    fn mount_lock() -> Option<fs::File> {
        fs::create_dir_all(otter_run_dir()).ok()?;
        let f = fs::File::create(otter_run_dir().join("mount.lock")).ok()?;
        f.lock().ok()?;
        Some(f)
    }

    /// Tells other Otter processes that this one is writing to a pen.
    fn writer_marker() -> std::path::PathBuf {
        otter_run_dir().join(format!("writing-{}", std::process::id()))
    }

    /// Another live Otter process is writing to a pen.
    fn other_writing() -> bool {
        let me = std::process::id().to_string();
        fs::read_dir(otter_run_dir())
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let name = e.file_name();
                let Some(pid) = name.to_str().and_then(|n| n.strip_prefix("writing-")) else {
                    return false;
                };
                if pid == me {
                    return false;
                }
                // Signal 0 only asks whether the process exists.
                let alive = pid.parse().is_ok_and(|p| {
                    !matches!(
                        nix::sys::signal::kill(nix::unistd::Pid::from_raw(p), None),
                        Err(nix::errno::Errno::ESRCH)
                    )
                });
                if !alive {
                    let _ = fs::remove_file(e.path());
                }
                alive
            })
    }

    /// Makes the pen holding `path` writable for as long as the guard lives.
    pub fn begin_write(path: &std::path::Path) -> Result<(), String> {
        let _lock = mount_lock();
        {
            let mut w = WRITERS.lock().unwrap();
            w.active += 1;
            if w.active == 1 {
                let _ = fs::write(writer_marker(), b"");
            }
        }
        if let Some(m) = mount_of(path)
            && m.ro
            && owned(&m.node)
            && let Err(e) = remount(&m.node, false)
        {
            end_write();
            return Err(e);
        }
        Ok(())
    }

    pub fn end_write() {
        let mut w = WRITERS.lock().unwrap();
        w.active = w.active.saturating_sub(1);
        w.last_release = Some(std::time::Instant::now());
        if w.active == 0 {
            let _ = fs::remove_file(writer_marker());
        }
    }

    /// This or another Otter process is writing to a pen.
    pub fn writing() -> bool {
        WRITERS.lock().unwrap().active > 0 || other_writing()
    }

    /// Switches idle pens Otter mounted back to read-only, a few seconds after
    /// the last write (`now` skips the wait, for the CLI at exit).
    pub fn settle_idle(now: bool) {
        let _lock = mount_lock();
        {
            let w = WRITERS.lock().unwrap();
            if w.active > 0 {
                return;
            }
            if !now && w.last_release.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(3)) {
                return;
            }
        }
        if other_writing() {
            return;
        }
        for m in mounts() {
            if !m.ro && m.node.starts_with("/dev/") && owned(&m.node) {
                // Data is on the pen already (every file is synced); this clears the dirty flag.
                if let Err(e) = remount(&m.node, true) {
                    crate::diag::warn(format!("could not switch {} back to read-only: {e}", m.node));
                }
            }
        }
    }

    pub fn forget() {
        *TRIED.lock().unwrap() = None;
        *PROBLEM.lock().unwrap() = None;
    }

    #[cfg(target_os = "linux")]
    pub fn problem() -> Option<String> {
        PROBLEM.lock().unwrap().clone()
    }

    /// Calls udisks' Filesystem.Check / Filesystem.Repair on an unmounted
    /// partition ("sde1"); both answer whether the filesystem is consistent
    /// (after the repair, for Repair). Runs fsck.vfat as udisks; no root needed.
    #[cfg(target_os = "linux")]
    pub fn udisks_fs(dev: &str, method: &str) -> Result<bool, String> {
        let obj = format!("/org/freedesktop/UDisks2/block_devices/{dev}");
        let out = std::process::Command::new("busctl")
            .args([
                "call",
                "--timeout=600",
                "org.freedesktop.UDisks2",
                &obj,
                "org.freedesktop.UDisks2.Filesystem",
                method,
                "a{sv}",
                "0",
            ])
            .output()
            .map_err(|e| format!("could not run busctl ({e})"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(text.trim() == "b true")
    }

    /// Check, and repair when damaged, an unmounted pen partition. Returns a
    /// note for the user when something was repaired.
    #[cfg(target_os = "linux")]
    pub fn check_and_repair(dev: &str) -> Result<Option<String>, String> {
        if is_tiptoi_dev(dev) {
            crate::diag::info(format!("/dev/{dev} is a tiptoi pen; not checking its filesystem"));
            return Ok(None);
        }
        match udisks_fs(dev, "Check")? {
            true => Ok(None),
            false => {
                crate::diag::warn(format!("filesystem on /dev/{dev} is damaged; repairing"));
                match udisks_fs(dev, "Repair")? {
                    true => {
                        crate::diag::info(format!("filesystem on /dev/{dev} repaired"));
                        Ok(Some(
                            "The pen's filesystem was damaged (an earlier write was cut off) and has been repaired."
                                .to_string(),
                        ))
                    }
                    false => Err(format!("the filesystem on /dev/{dev} could not be repaired")),
                }
            }
        }
    }

    /// Repairs the pen mounted at (or containing) `path`: unmount, check and
    /// repair, mount again. Returns the mount point after remounting.
    #[cfg(target_os = "linux")]
    pub fn repair_mounted(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
        let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        let (node, mp) = mounts
            .lines()
            .filter_map(|l| {
                let mut it = l.split(' ');
                let node = it.next()?;
                let mp = super::unescape_mount(it.next()?);
                Some((node.to_string(), mp))
            })
            .filter(|(node, mp)| node.starts_with("/dev/") && path.starts_with(mp))
            .max_by_key(|(_, mp)| mp.len())
            .ok_or_else(|| format!("{} is not on a mounted device", path.display()))?;
        let dev = node.trim_start_matches("/dev/").to_string();
        let run = |args: &[&str]| -> Result<String, String> {
            let o = std::process::Command::new("udisksctl")
                .args(args)
                .output()
                .map_err(|e| format!("could not run udisksctl ({e})"))?;
            if o.status.success() {
                Ok(String::from_utf8_lossy(&o.stdout).into_owned())
            } else {
                Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
            }
        };
        crate::diag::warn(format!("repairing the filesystem of {node} (mounted at {mp})"));
        // Mark it as tried so automount does not mount it again meanwhile.
        if let Some(seq) = diskseq_of(&dev) {
            TRIED
                .lock()
                .unwrap()
                .get_or_insert_with(HashSet::new)
                .insert(format!("{node}#{}", seq.trim()));
        }
        run(&["unmount", "--no-user-interaction", "-b", &node])
            .map_err(|e| format!("could not unmount the pen for the repair: {e}"))?;
        let repaired = check_and_repair(&dev);
        let mounted = run(&["mount", "--no-user-interaction", "-b", &node]);
        let note = repaired?;
        let out = mounted.map_err(|e| format!("repaired, but could not mount the pen again: {e}"))?;
        // "Mounted /dev/sde1 at /run/media/user/XXXX-XXXX"
        let new_mp = out
            .trim()
            .rsplit_once(" at ")
            .map(|(_, p)| std::path::PathBuf::from(p.trim_end_matches('.')))
            .unwrap_or_else(|| std::path::PathBuf::from(&mp));
        crate::diag::info(format!(
            "pen filesystem {} and mounted again at {}",
            if note.is_some() { "repaired" } else { "checked (no damage found)" },
            new_mp.display()
        ));
        Ok(new_mp)
    }

    /// Mounts plugged-in but unmounted SONiX pen partitions through udisks, the
    /// way a desktop automounter would (KDE, for one, does not automount by
    /// default). Each attach is tried once, so a refused mount is not retried on
    /// every poll; `forget` clears that for an explicit retry.
    #[cfg(target_os = "linux")]
    pub fn run() {
        if disabled() {
            return;
        }
        let mounts = mounts();
        let Ok(blocks) = fs::read_dir("/sys/block") else {
            return;
        };
        let mut seen_pen = false;
        for b in blocks.flatten() {
            let sys = b.path();
            // The pen shows up twice: as a disk (sdX, the storage) and as a small
            // read-only CD-ROM (srN) holding the firmware image; only the disk counts.
            if !b.file_name().to_string_lossy().starts_with("sd") {
                continue;
            }
            let vendor = fs::read_to_string(sys.join("device/vendor")).unwrap_or_default();
            let v = vendor.trim();
            if !v.eq_ignore_ascii_case("SONiX") && !v.eq_ignore_ascii_case("Tiptoi") {
                continue;
            }
            seen_pen = true;
            let disk = b.file_name().to_string_lossy().into_owned();
            // diskseq changes on every attach, so a replugged pen is tried again.
            let seq = fs::read_to_string(sys.join("diskseq")).unwrap_or_default();
            // Partitions are subdirectories named after the disk (sde1, ...); a
            // partitionless stick carries the filesystem on the disk itself.
            let mut devs: Vec<String> = fs::read_dir(&sys)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(&disk) && n != &disk)
                .collect();
            if devs.is_empty() {
                devs.push(disk.clone());
            }
            for dev in devs {
                let node = format!("/dev/{dev}");
                if let Some(m) = mounts.iter().find(|m| m.node == node) {
                    if !m.ro
                        && !owned(&node)
                        && !writing()
                        && TRIED
                            .lock()
                            .unwrap()
                            .get_or_insert_with(HashSet::new)
                            .insert(format!("adopt:{node}#{}", seq.trim()))
                    {
                        adopt(&node, &dev);
                    }
                    continue;
                }
                if !TRIED
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashSet::new)
                    .insert(format!("{node}#{}", seq.trim()))
                {
                    continue;
                }
                crate::diag::info(format!("automount: trying {node} ({v} pen)"));
                // A write cut off by a hanging pen can leave the FAT damaged; Linux then
                // turns the pen read-only on the first write. Check before mounting.
                match check_and_repair(&dev) {
                    Ok(Some(note)) => *REPAIRED.lock().unwrap() = Some(note),
                    Ok(None) => {}
                    Err(e) => crate::diag::warn(format!("automount: filesystem check of {node} failed: {e}")),
                }
                // Read-only while idle: Linux marks a writable FAT volume dirty until it is
                // unmounted, so a pen pulled out while mounted rw needs a repair elsewhere.
                let out = std::process::Command::new("udisksctl")
                    .args(["mount", "--no-user-interaction", "-o", "ro", "-b", &node])
                    .output();
                *PROBLEM.lock().unwrap() = match out {
                    Ok(o) if o.status.success() => {
                        mark_owned(&node);
                        None
                    }
                    Ok(o) => Some(format!(
                        "Pen found at {node} but mounting failed: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    )),
                    Err(e) => Some(format!(
                        "Pen found at {node} but could not run udisksctl ({e}); mount it by hand"
                    )),
                };
                match PROBLEM.lock().unwrap().as_deref() {
                    Some(p) => crate::diag::warn(format!("automount: {p}")),
                    None => crate::diag::info(format!("automount: mounted {node}")),
                }
            }
        }
        if !seen_pen {
            *PROBLEM.lock().unwrap() = None;
        }
        settle_idle(false);
    }

    /// Switches pens Finder mounted writable to read-only (after a check), once per
    /// plug-in, and idle pens back to read-only after a write.
    #[cfg(target_os = "macos")]
    pub fn run() {
        if disabled() {
            return;
        }
        let pens: Vec<Mount> = {
            // Not in the middle of another process's remount, where the pen is briefly gone.
            let _lock = mount_lock();
            mounts().into_iter().filter(|m| m.node.starts_with("/dev/") && is_pen(&m.mp)).collect()
        };
        {
            // A pen that was unplugged is checked again when it comes back.
            let mut tried = TRIED.lock().unwrap();
            let tried = tried.get_or_insert_with(HashSet::new);
            tried.retain(|k| pens.iter().any(|m| *k == format!("adopt:{}", m.node)));
        }
        for m in &pens {
            if crate::tiptoi::is_tiptoi_root(&m.mp) {
                NO_FSCK.lock().unwrap().get_or_insert_with(HashSet::new).insert(m.node.clone());
            }
            if !m.ro
                && !writing()
                && TRIED
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashSet::new)
                    .insert(format!("adopt:{}", m.node))
            {
                adopt(&m.node, &m.node);
            }
        }
        settle_idle(false);
    }

    /// Repairs the pen mounted at (or containing) `path`: unmount, check and repair,
    /// mount again read-only. Returns the mount point after remounting.
    #[cfg(target_os = "macos")]
    pub fn repair_mounted(path: &std::path::Path) -> Result<PathBuf, String> {
        let m = mount_of(path).ok_or_else(|| format!("{} is not on a mounted device", path.display()))?;
        if crate::tiptoi::is_tiptoi_root(&m.mp) {
            NO_FSCK.lock().unwrap().get_or_insert_with(HashSet::new).insert(m.node.clone());
        }
        let _lock = mount_lock();
        crate::diag::warn(format!("repairing the filesystem of {} (mounted at {})", m.node, m.mp.display()));
        unmount(&m.node).map_err(|e| format!("could not unmount the pen for the repair: {e}"))?;
        let repaired = check_and_repair(&m.node);
        let mounted = mount(&m.node, true);
        repaired?;
        mounted.map_err(|e| format!("repaired, but could not mount the pen again: {e}"))?;
        Ok(mounts().into_iter().find(|x| x.node == m.node).map(|x| x.mp).unwrap_or(m.mp))
    }
}

/// Held while writing to a pen; see `Pen::write_guard`.
pub struct WriteGuard(());

impl Drop for WriteGuard {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        automount::end_write();
    }
}

/// Strips the NUL padding the pen firmware writes into its text files.
fn clean_line(l: &str) -> &str {
    l.split('\0').next().unwrap_or("").trim()
}

/// Pads a MID to the five digits used in file names and on the server.
pub fn mid5(mid: &str) -> String {
    format!("{:0>5}", mid.trim())
}

/// Case-insensitive child lookup; vfat is case-insensitive, other mounts may not be.
pub fn find_ci(dir: &Path, name: &str) -> PathBuf {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                return e.path();
            }
        }
    }
    dir.join(name)
}

/// One writer per pen at a time, whatever writes (BOOKii and tiptoi jobs, several at once):
/// downloads and unpacking run in parallel, writing to the pen never does. Not reentrant.
pub fn write_lock(root: &Path) -> std::sync::MutexGuard<'static, ()> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static LOCKS: Mutex<Option<HashMap<PathBuf, &'static Mutex<()>>>> = Mutex::new(None);
    let lock = *LOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .entry(root.to_path_buf())
        .or_insert_with(|| Box::leak(Box::new(Mutex::new(()))));
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// `OTTER_MOUNTS`: folders that stand in for the mounted drives (tests, GUI harness).
pub(crate) fn fake_mounts() -> Option<Vec<PathBuf>> {
    let v = std::env::var_os("OTTER_MOUNTS").filter(|v| !v.is_empty())?;
    Some(std::env::split_paths(&v).collect())
}

impl Pen {
    pub fn open(root: PathBuf) -> Result<Pen> {
        let pen = Pen { root };
        if !pen.settings_path().is_file() {
            bail!(
                "{} is not a supported pen (no configure/settings.ini)",
                pen.root.display()
            );
        }
        Ok(pen)
    }

    /// Returns all mounted pen root paths across Linux, macOS, and Windows.
    pub fn detect_all() -> Vec<PathBuf> {
        let mut found = Vec::new();
        if let Some(roots) = fake_mounts() {
            found.extend(roots.into_iter().filter(|r| find_ci(&find_ci(r, "configure"), "settings.ini").is_file()));
            return found;
        }
        #[cfg(target_os = "linux")]
        {
            automount::run();
            let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
            for line in mounts.lines() {
                let Some(mp) = line.split(' ').nth(1) else {
                    continue;
                };
                let mp = unescape_mount(mp);
                let root = PathBuf::from(&mp);
                if find_ci(&find_ci(&root, "configure"), "settings.ini").is_file()
                    && !found.contains(&root)
                {
                    found.push(root);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            automount::run();
            if let Ok(rd) = fs::read_dir("/Volumes") {
                for e in rd.flatten() {
                    let root = e.path();
                    if find_ci(&find_ci(&root, "configure"), "settings.ini").is_file()
                        && !found.contains(&root)
                    {
                        found.push(root);
                    }
                }
            }
        }
        #[cfg(windows)]
        {
            for letter in b'D'..=b'Z' {
                let root = PathBuf::from(format!("{}:\\", letter as char));
                if find_ci(&find_ci(&root, "configure"), "settings.ini").is_file()
                    && !found.contains(&root)
                {
                    found.push(root);
                }
            }
        }
        found
    }

    /// Forgets which plugged-in pens automount already tried, so the next
    /// detection tries them again (an explicit "search again").
    pub fn retry_mount() {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        automount::forget();
    }

    pub(crate) fn ensure_automount() {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        automount::run();
    }

    /// Unmounts and safely ejects the pen mounted at `root`.
    pub fn eject(root: &Path) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let m = automount::mount_of(root).context("pen is not mounted")?;
            automount::mark_ejected(&m.node);
            let o = std::process::Command::new("udisksctl")
                .args(["unmount", "--no-user-interaction", "-b", &m.node])
                .output()?;
            if !o.status.success() {
                bail!("{}", String::from_utf8_lossy(&o.stderr).trim());
            }
            let _ = std::process::Command::new("udisksctl")
                .args(["power-off", "--no-user-interaction", "-b", &m.node])
                .output();
            Ok(())
        }
        #[cfg(target_os = "macos")]
        {
            let m = automount::mount_of(root).context("pen is not mounted")?;
            let o = std::process::Command::new("/usr/sbin/diskutil")
                .args(["eject", &m.node])
                .output()?;
            if !o.status.success() {
                bail!("{}", String::from_utf8_lossy(&o.stderr).trim());
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = root;
            bail!("eject through your system's safely-remove hardware icon")
        }
    }

    /// Makes the pen writable until the returned guard is dropped (Linux and macOS).
    /// Idle pens stay read-only, so unplugging is always safe.
    pub fn write_guard(path: &Path) -> std::result::Result<WriteGuard, String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        automount::begin_write(path)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = path;
        Ok(WriteGuard(()))
    }

    /// Whether Otter is writing to a pen right now.
    pub fn writing() -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return automount::writing();
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        false
    }

    /// Whether the pen at `root` is mounted read-only right now (None: unknown).
    pub fn mounted_read_only(root: &Path) -> Option<bool> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return automount::mounts().into_iter().find(|m| m.mp == root).map(|m| m.ro);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = root;
            None
        }
    }

    /// Switches idle pens back to read-only now (CLI, before exiting).
    pub fn settle() {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        automount::settle_idle(true);
    }

    /// A note when Otter repaired a damaged pen filesystem while mounting it.
    pub fn take_repair_note() -> Option<String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return automount::take_repair_note();
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        None
    }

    /// Repairs the filesystem of the pen holding `path` (unmount, fsck through
    /// udisks or diskutil, mount again). Linux and macOS.
    pub fn repair_at(path: &Path) -> std::result::Result<PathBuf, String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return automount::repair_mounted(path);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Err(format!(
            "automatic repair is not available on this system; check the pen's drive with your system's disk tool ({})",
            path.display()
        ))
    }

    /// Why a pen that is plugged in could not be mounted, if that happened.
    pub fn mount_problem() -> Option<String> {
        #[cfg(target_os = "linux")]
        return automount::problem();
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// Finds a mounted pen by looking for configure/settings.ini on every mount.
    pub fn detect() -> Result<Pen> {
        let mut found = Self::detect_all();
        match found.len() {
            0 => match Self::mount_problem() {
                Some(p) => bail!("{p} (or pass --pen <mountpoint>)"),
                None => bail!("no pen found; is it plugged in and mounted? (or pass --pen <mountpoint>)"),
            },
            1 => Ok(Pen {
                root: found.remove(0),
            }),
            _ => bail!(
                "several pens mounted, pick one with --pen: {}",
                found
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    pub fn config_dir(&self) -> PathBuf {
        find_ci(&self.root, "configure")
    }
    pub fn book_dir(&self) -> PathBuf {
        find_ci(&self.root, "book")
    }
    pub fn music_dir(&self) -> PathBuf {
        find_ci(&self.root, "mp3")
    }
    pub fn record_dir(&self) -> PathBuf {
        find_ci(&self.root, "record")
    }
    pub fn diyrecord_dir(&self) -> PathBuf {
        find_ci(&self.root, "diyrecord")
    }
    pub fn settings_path(&self) -> PathBuf {
        find_ci(&find_ci(&self.root, "configure"), "settings.ini")
    }
    fn tbd_path(&self) -> PathBuf {
        find_ci(&self.config_dir(), "TBD.TXT")
    }

    pub fn settings(&self) -> Result<Settings> {
        let raw = fs::read(self.settings_path()).context("reading settings.ini")?;
        let text = String::from_utf8_lossy(&raw);
        let mut s = Settings::default();
        for l in text.lines() {
            let l = clean_line(l);
            if let Some((k, v)) = l.split_once('=') {
                s.values
                    .insert(k.trim().to_string(), clean_line(v).to_string());
            }
        }
        Ok(s)
    }

    fn read_mid_list(path: &Path) -> Vec<String> {
        let Ok(raw) = fs::read(path) else {
            return vec![];
        };
        let text = String::from_utf8_lossy(&raw);
        let mut out = Vec::new();
        for l in text.lines() {
            let l = clean_line(l);
            let l = l.strip_prefix("MID=").unwrap_or(l);
            if l.starts_with(|c: char| c.is_ascii_digit()) {
                let digits: String = l.chars().take_while(|c| c.is_ascii_digit()).collect();
                let m = mid5(&digits);
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        out
    }

    /// Books the pen asked for (tapped but not on the pen).
    pub fn tbd(&self) -> Vec<String> {
        Self::read_mid_list(&self.tbd_path())
    }

    /// Rewrites TBD.TXT atomically without `mid`.
    pub fn remove_from_tbd(&self, mid: &str) -> Result<()> {
        use std::io::Write;
        let p = self.tbd_path();
        if !p.exists() {
            return Ok(());
        }
        let rest: Vec<String> = self.tbd().into_iter().filter(|m| m != mid).collect();
        let body: String = rest.iter().map(|m| format!("MID={m}\r\n")).collect();
        let mut part_os = p.as_os_str().to_os_string();
        part_os.push(".part");
        let part = PathBuf::from(part_os);
        let mut f = fs::File::create(&part)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&part, &p)?;
        Ok(())
    }

    pub fn books(&self) -> Result<Vec<Book>> {
        let dir = self.book_dir();
        let mut map: BTreeMap<String, Book> = BTreeMap::new();
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => return Ok(vec![]),
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some((stem, ext)) = name.rsplit_once('.') else {
                continue;
            };
            let ext_low = ext.to_ascii_lowercase();
            if !matches!(ext_low.as_str(), "kii" | "png" | "txt") {
                continue;
            }
            let Some((mid, area)) = stem.split_once('_') else {
                continue;
            };
            if mid.is_empty() || !mid.chars().all(|c| c.is_ascii_digit()) {
                continue; // also skips macOS "._" AppleDouble files
            }
            let Ok(md) = e.metadata() else { continue };
            if md.len() == 0 {
                continue;
            }
            let b = map.entry(stem.to_string()).or_insert_with(|| Book {
                mid: mid5(mid),
                area: area.to_string(),
                base: dir.join(stem),
                ..Default::default()
            });
            match ext_low.as_str() {
                "kii" => {
                    b.kii_len = Some(md.len());
                    b.kii_mtime = md.modified().ok();
                }
                "png" => b.has_png = true,
                "txt" => {
                    b.has_txt = true;
                    b.meta = parse_txt(&fs::read(e.path()).unwrap_or_default());
                }
                _ => {}
            }
        }
        Ok(map.into_values().collect())
    }

    /// Not under `write_lock`: a delete must not wait behind a long copy. Callers that race a
    /// transfer hold `sync::PEN_COMMIT_LOCK`, which the copy also takes before its rename.
    pub fn delete_book(&self, b: &Book) -> Result<()> {
        for ext in [
            "kii", "png", "txt", "part", "kii.part", "png.part", "txt.part",
        ] {
            let main = b.path(ext);
            if main.exists() {
                fs::remove_file(&main).with_context(|| format!("deleting {}", main.display()))?;
            }
            if let Some(stem) = b.base.file_name() {
                let apple = b
                    .base
                    .with_file_name(format!("._{}.{ext}", stem.to_string_lossy()));
                if apple.exists() {
                    fs::remove_file(&apple)
                        .with_context(|| format!("deleting {}", apple.display()))?;
                }
            }
        }
        let _ = self.remove_from_tbd(&b.mid);
        Ok(())
    }

    /// Junk left by macOS/Windows explorers in book/.
    pub fn junk_files(&self) -> Vec<PathBuf> {
        let mut out = vec![];
        if let Ok(rd) = fs::read_dir(self.book_dir()) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("._")
                    || n == ".DS_Store"
                    || n.eq_ignore_ascii_case("Thumbs.db")
                    || n.ends_with(".part")
                {
                    out.push(e.path());
                }
            }
        }
        out
    }

    pub fn music(&self) -> Vec<PathBuf> {
        let mut out = vec![];
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            if let Ok(rd) = fs::read_dir(d) {
                for e in rd.flatten() {
                    let p = e.path();
                    let n = e.file_name().to_string_lossy().to_lowercase();
                    if p.is_dir() {
                        walk(&p, out);
                    } else if !n.starts_with('.') && (n.ends_with(".mp3") || n.ends_with(".wav")) {
                        out.push(p);
                    }
                }
            }
        }
        walk(&self.music_dir(), &mut out);
        out.sort();
        out
    }

    /// Copies an mp3/wav file into mp3/ atomically via .part + fsync + rename.
    pub fn add_music(&self, src: &Path) -> Result<PathBuf> {
        use std::io::{Read, Write};
        let name = src.file_name().context("source file has no name")?;
        let lower = name.to_string_lossy().to_lowercase();
        if !(lower.ends_with(".mp3") || lower.ends_with(".wav")) {
            bail!("only .mp3 and .wav files are supported by the pen");
        }
        let dir = self.music_dir();
        fs::create_dir_all(&dir)?;
        let dest = dir.join(name);
        let mut part_os = dest.as_os_str().to_os_string();
        part_os.push(".part");
        let part = PathBuf::from(part_os);
        let mut r = fs::File::open(src)?;
        let mut w = fs::File::create(&part)?;
        let mut buf = vec![0u8; 512 << 10];
        let mut since_sync = 0u64;
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            since_sync += n as u64;
            if since_sync >= (4 << 20) {
                w.sync_data()?;
                since_sync = 0;
            }
        }
        w.sync_all()?;
        drop(w);
        fs::rename(&part, &dest)?;
        Ok(dest)
    }

    pub fn delete_music(&self, path: &Path) -> Result<()> {
        let dir = fs::canonicalize(self.music_dir()).unwrap_or_else(|_| self.music_dir());
        let canon =
            fs::canonicalize(path).with_context(|| format!("missing {}", path.display()))?;
        if !canon.starts_with(&dir) {
            bail!("refusing to delete file outside mp3/");
        }
        fs::remove_file(&canon)?;
        Ok(())
    }

    /// Imports a local .kii or .zip book archive into book/, skipping macOS junk.
    pub fn import_local_book(&self, src: &Path) -> Result<Vec<String>> {
        use std::io::{Read, Write};
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        let book_dir = self.book_dir();
        fs::create_dir_all(&book_dir)?;
        let mut imported = vec![];
        match ext.as_str() {
            "kii" | "png" | "txt" => {
                let name = src
                    .file_name()
                    .context("missing file name")?
                    .to_string_lossy()
                    .to_string();
                let dest = book_dir.join(&name);
                let mut part_os = dest.as_os_str().to_os_string();
                part_os.push(".part");
                let part = PathBuf::from(part_os);
                let mut r = fs::File::open(src)?;
                let mut w = fs::File::create(&part)?;
                let mut buf = vec![0u8; 512 << 10];
                let mut since_sync = 0u64;
                loop {
                    let n = r.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    w.write_all(&buf[..n])?;
                    since_sync += n as u64;
                    if since_sync >= (4 << 20) {
                        w.sync_data()?;
                        since_sync = 0;
                    }
                }
                w.sync_all()?;
                drop(w);
                fs::rename(&part, &dest)?;
                imported.push(name);
            }
            "zip" => {
                let mut z = zip::ZipArchive::new(fs::File::open(src)?)?;
                for i in 0..z.len() {
                    let mut f = z.by_index(i)?;
                    let name = f.name()?.to_string();
                    if name.starts_with("__MACOSX") || name.ends_with('/') || name.ends_with('\\') {
                        continue;
                    }
                    let base = name.rsplit(['/', '\\']).next().unwrap_or("").to_string();
                    if base.is_empty()
                        || base.starts_with('.')
                        || base.contains("..")
                        || base.contains(':')
                        || base.contains('\0')
                    {
                        continue;
                    }
                    let mut comps = Path::new(&base).components();
                    if !matches!(
                        (comps.next(), comps.next()),
                        (Some(std::path::Component::Normal(_)), None)
                    ) {
                        continue;
                    }
                    let lower = base.to_lowercase();
                    if !(lower.ends_with(".kii")
                        || lower.ends_with(".png")
                        || lower.ends_with(".txt"))
                    {
                        continue;
                    }
                    let dest = book_dir.join(&base);
                    let mut part_os = dest.as_os_str().to_os_string();
                    part_os.push(".part");
                    let part = PathBuf::from(part_os);
                    let mut w = fs::File::create(&part)?;
                    let mut buf = vec![0u8; 512 << 10];
                    let mut since_sync = 0u64;
                    loop {
                        let n = f.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        w.write_all(&buf[..n])?;
                        since_sync += n as u64;
                        if since_sync >= (4 << 20) {
                            w.sync_data()?;
                            since_sync = 0;
                        }
                    }
                    w.sync_all()?;
                    drop(w);
                    fs::rename(&part, &dest)?;
                    imported.push(base);
                }
            }
            _ => bail!("unsupported book file (expected .kii, .zip, .png, or .txt)"),
        }
        Ok(imported)
    }

    /// Lists audio recordings in record/ and diyrecord/ as (folder, path, bytes).
    pub fn recordings(&self) -> Vec<(String, PathBuf, u64)> {
        let mut out = vec![];
        fn walk(tag: &str, d: &Path, out: &mut Vec<(String, PathBuf, u64)>) {
            if let Ok(rd) = fs::read_dir(d) {
                for e in rd.flatten() {
                    let p = e.path();
                    let n = e.file_name().to_string_lossy().to_string();
                    if p.is_dir() {
                        walk(tag, &p, out);
                    } else if !n.starts_with('.') {
                        let len = e.metadata().map(|m| m.len()).unwrap_or(0);
                        out.push((tag.to_string(), p, len));
                    }
                }
            }
        }
        walk("record", &self.record_dir(), &mut out);
        walk("diyrecord", &self.diyrecord_dir(), &mut out);
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out
    }

    /// Total and free bytes of the pen's file system.
    pub fn space(&self) -> Option<(u64, u64)> {
        fs_space(&self.root)
    }
}

pub fn fs_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let s = nix::sys::statvfs::statvfs(path).ok()?;
        let f = s.fragment_size() as u64;
        Some((s.blocks() as u64 * f, s.blocks_available() as u64 * f))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                lp_directory_name: *const u16,
                lp_free_bytes_available: *mut u64,
                lp_total_number_of_bytes: *mut u64,
                lp_total_number_of_free_bytes: *mut u64,
            ) -> i32;
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut avail = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok != 0 { Some((total, avail)) } else { None }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// Parses the "Key: value" book description; only the first ':' separates.
pub fn parse_txt(raw: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(raw);
    let mut m = BTreeMap::new();
    for l in text.lines() {
        if let Some((k, v)) = l.split_once(':') {
            m.insert(k.trim().to_string(), clean_line(v).to_string());
        }
    }
    m
}

#[cfg(target_os = "linux")]
pub(crate) fn unescape_mount(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push(u8::from_str_radix(&s[i + 1..i + 4], 8).unwrap_or(b'?'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn human(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.1} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1} MB", n / 1e6)
    } else {
        format!("{:.0} KB", n / 1e3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tessloff_and_kondoo_txt() {
        let raw = b"Name: Adventskalender-Haus\r\nPublisher: Kondoo\r\nBook Version: 3\r\nURL: <img src=\"http://x\">\r\nBook Area Code: en\r\n";
        let m = parse_txt(raw);
        assert_eq!(
            m.get("Name").map(String::as_str),
            Some("Adventskalender-Haus")
        );
        assert_eq!(m.get("Book Version").map(String::as_str), Some("3"));
        assert_eq!(
            m.get("URL").map(String::as_str),
            Some("<img src=\"http://x\">")
        );
    }

    #[test]
    fn parses_nul_padded_tbd_and_txt() {
        let dir = std::env::temp_dir().join(format!("otter_pen_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let tbd_file = dir.join("TBD.TXT");
        fs::write(&tbd_file, b"MID=9990\r\n\0\0\0\n09540\0\0").unwrap();
        assert_eq!(Pen::read_mid_list(&tbd_file), vec!["09990", "09540"]);

        let meta = parse_txt(b"Name: Example Book\0\0\r\nBook Version: 3\0\r\n");
        assert_eq!(meta.get("Name").map(String::as_str), Some("Example Book"));
        assert_eq!(meta.get("Book Version").map(String::as_str), Some("3"));

        let book_dir = dir.join("book");
        fs::create_dir_all(&book_dir).unwrap();
        fs::write(book_dir.join("09540_en.kii.part"), b"partial").unwrap();
        fs::write(book_dir.join("09540_en.part"), b"legacy").unwrap();
        fs::write(book_dir.join("09540_en.kii"), b"real").unwrap();
        let pen = Pen { root: dir.clone() };
        let books = pen.books().unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].mid, "09540");
        assert_eq!(books[0].area, "en");
        let _ = fs::remove_dir_all(&dir);
    }

    fn fake_pen(upper: bool) -> (tempfile::TempDir, Pen) {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, book) = if upper { ("CONFIGURE", "BOOK") } else { ("configure", "book") };
        fs::create_dir_all(dir.path().join(cfg)).unwrap();
        fs::create_dir_all(dir.path().join(book)).unwrap();
        let ini = if upper { "SETTINGS.INI" } else { "settings.ini" };
        fs::write(dir.path().join(cfg).join(ini), "firmwareVersion=12\r\n").unwrap();
        let pen = Pen::open(dir.path().to_path_buf()).unwrap();
        (dir, pen)
    }

    #[test]
    fn finds_folders_in_any_case() {
        // Linux and macOS may mount the pen case-sensitively; Windows never does.
        let (dir, pen) = fake_pen(true);
        assert_eq!(pen.settings().unwrap().int("firmwareVersion"), Some(12));
        assert_eq!(pen.book_dir(), dir.path().join("BOOK"));
        assert_eq!(pen.music_dir(), dir.path().join("mp3"));
    }

    #[test]
    fn reports_disk_space() {
        let (_dir, pen) = fake_pen(false);
        let (total, free) = pen.space().expect("disk space on this system");
        assert!(total > 0 && free <= total);
    }

    #[test]
    fn rejects_a_folder_without_settings() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Pen::open(dir.path().to_path_buf()).is_err());
    }

    #[test]
    fn imports_a_zip_without_mac_junk() {
        use std::io::Write;
        let (dir, pen) = fake_pen(false);
        let zip_path = dir.path().join("book.zip");
        let mut z = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in [
            ("Book/09540_de.kii", &b"kii"[..]),
            ("Book/09540_de.png", b"png"),
            ("Book/09540_de.txt", b"Name: X\r\n"),
            ("__MACOSX/Book/._09540_de.kii", b"junk"),
            ("Book/.DS_Store", b"junk"),
            ("Book/readme.pdf", b"junk"),
        ] {
            z.start_file(name, opts).unwrap();
            z.write_all(body).unwrap();
        }
        z.finish().unwrap();

        let mut got = pen.import_local_book(&zip_path).unwrap();
        got.sort();
        assert_eq!(got, ["09540_de.kii", "09540_de.png", "09540_de.txt"]);
        let mut files: Vec<_> = fs::read_dir(pen.book_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert_eq!(files, got);
    }

    #[test]
    fn music_add_and_delete_stay_inside_mp3() {
        let (dir, pen) = fake_pen(false);
        let song = dir.path().join("song.MP3");
        fs::write(&song, b"id3").unwrap();
        let added = pen.add_music(&song).unwrap();
        assert_eq!(fs::read(&added).unwrap(), b"id3");
        assert_eq!(pen.music(), vec![added.clone()]);

        let doc = dir.path().join("notes.txt");
        fs::write(&doc, b"x").unwrap();
        assert!(pen.add_music(&doc).is_err());
        assert!(pen.delete_music(&doc).is_err());
        assert!(doc.exists());

        pen.delete_music(&added).unwrap();
        assert!(pen.music().is_empty());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn reads_macos_mount_list() {
        let text = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                    devfs on /dev (devfs, local, nobrowse)\n\
                    /dev/disk4s1 on /Volumes/BOOKII PEN (msdos, local, nodev, nosuid, noowners)\n\
                    /dev/disk5s1 on /Volumes/PEN (x) (msdos, local, nodev, nosuid, read-only, noowners)\n";
        let m = automount::parse_mac_mounts(text);
        assert_eq!(m.len(), 4);
        assert_eq!(m[2].node, "/dev/disk4s1");
        assert_eq!(m[2].mp, Path::new("/Volumes/BOOKII PEN"));
        assert!(!m[2].ro);
        assert_eq!(m[3].mp, Path::new("/Volumes/PEN (x)"));
        assert!(m[3].ro);
        assert!(m[0].ro);
    }

    #[test]
    fn removing_a_book_updates_tbd() {
        let (_dir, pen) = fake_pen(false);
        fs::write(pen.config_dir().join("TBD.TXT"), "MID=9540\r\nMID=123\r\n").unwrap();
        for f in ["09540_de.kii", "09540_de.png", "._09540_de.kii"] {
            fs::write(pen.book_dir().join(f), b"x").unwrap();
        }
        let books = pen.books().unwrap();
        assert_eq!(books.len(), 1);
        pen.delete_book(&books[0]).unwrap();
        assert!(pen.books().unwrap().is_empty());
        assert_eq!(fs::read_dir(pen.book_dir()).unwrap().count(), 0);
        assert_eq!(pen.tbd(), ["00123"]);
    }
}
