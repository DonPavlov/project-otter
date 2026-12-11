//! Runs the `otter` binary against fake pens in temp folders, offline and away from the user's
//! own config, cache and logs (OTTER_HOME), on every platform the release is built for.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Env {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("otter-home")
    }

    /// A pen with two books, one requested book and some explorer junk.
    fn pen(&self) -> PathBuf {
        let root = self.dir.path().join("PEN");
        let cfg = root.join("configure");
        let book = root.join("book");
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(&book).unwrap();
        fs::write(
            cfg.join("settings.ini"),
            "firmwareVersion=12\r\nImageVersion=7\r\nPenId=TEST01\r\n",
        )
        .unwrap();
        fs::write(cfg.join("TBD.TXT"), "MID=9541\r\n").unwrap();
        for (mid, name) in [("09540", "Drachen"), ("01234", "Bauernhof")] {
            fs::write(book.join(format!("{mid}_de.kii")), vec![1u8; 2048]).unwrap();
            fs::write(book.join(format!("{mid}_de.png")), b"png").unwrap();
            fs::write(
                book.join(format!("{mid}_de.txt")),
                format!("Name: {name}\r\nPublisher: Test\r\nBook Version: 3\r\n"),
            )
            .unwrap();
        }
        for junk in ["._09540_de.kii", ".DS_Store", "Thumbs.db", "01234_de.kii.part"] {
            fs::write(book.join(junk), b"junk").unwrap();
        }
        root
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_otter"))
            .args(args)
            .env("OTTER_HOME", self.home())
            // Any server request fails at once instead of reaching the internet.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("GITHUB_TOKEN")
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "otter {args:?} failed\nstdout:\n{text}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn help_lists_commands() {
    let out = Env::new().ok(&["--help"]);
    for cmd in ["info", "list", "sync", "catalog", "clean", "recordings"] {
        assert!(out.contains(cmd), "{cmd} missing from --help:\n{out}");
    }
}

#[test]
fn info_reads_settings_and_storage() {
    let env = Env::new();
    let pen = env.pen();
    // Today's server answers, as `sync` would have cached them.
    let cache = env.home().join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("software_firmware.json"), "13").unwrap();
    fs::write(cache.join("software_imageiso.json"), "7").unwrap();
    let out = env.ok(&["--pen", s(&pen), "info"]);
    assert!(out.contains("firmwareVersion") && out.contains("12"), "{out}");
    assert!(out.contains("Storage:"), "no disk space shown:\n{out}");
    assert!(out.contains("Books:     2"), "{out}");
    assert!(out.contains("Requested: 09541"), "{out}");
    assert!(out.contains("Server:    firmware 13 (pen 12), image 7 (pen 7)"), "{out}");
}

#[test]
fn list_ignores_junk_and_partial_files() {
    let env = Env::new();
    let pen = env.pen();
    let out = env.ok(&["--pen", s(&pen), "list"]);
    assert!(out.contains("09540") && out.contains("Drachen"), "{out}");
    assert!(out.contains("01234") && out.contains("Bauernhof"), "{out}");
    assert!(out.contains("2 books"), "{out}");
    assert!(!out.contains("._"), "{out}");
}

#[test]
fn works_with_upper_case_folders() {
    let env = Env::new();
    let pen = env.pen();
    fs::rename(pen.join("configure"), pen.join("CONFIGURE.tmp")).unwrap();
    fs::rename(pen.join("CONFIGURE.tmp"), pen.join("CONFIGURE")).unwrap();
    fs::rename(pen.join("book"), pen.join("BOOK.tmp")).unwrap();
    fs::rename(pen.join("BOOK.tmp"), pen.join("BOOK")).unwrap();
    let out = env.ok(&["--pen", s(&pen), "list"]);
    assert!(out.contains("2 books"), "{out}");
}

#[test]
fn not_a_pen_is_an_error() {
    let env = Env::new();
    let out = env.run(&["--pen", s(env.dir.path()), "list"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a supported pen"));
}

#[test]
fn clean_removes_only_junk() {
    let env = Env::new();
    let pen = env.pen();
    env.ok(&["--pen", s(&pen), "clean", "--yes"]);
    let mut left: Vec<String> = fs::read_dir(pen.join("book"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "01234_de.kii",
            "01234_de.png",
            "01234_de.txt",
            "09540_de.kii",
            "09540_de.png",
            "09540_de.txt"
        ]
    );
    assert!(env.ok(&["--pen", s(&pen), "clean", "--yes"]).contains("nothing to clean"));
}

#[test]
fn remove_deletes_a_book() {
    let env = Env::new();
    let pen = env.pen();
    env.ok(&["--pen", s(&pen), "remove", "9540", "--yes"]);
    let out = env.ok(&["--pen", s(&pen), "list"]);
    assert!(!out.contains("09540") && out.contains("1 books"), "{out}");
    assert!(!pen.join("book").join("._09540_de.kii").exists());

    let missing = env.run(&["--pen", s(&pen), "remove", "9540", "--yes"]);
    assert!(!missing.status.success());
}

#[test]
fn recordings_backup_and_restore() {
    let env = Env::new();
    let pen = env.pen();
    let rec = pen.join("record");
    fs::create_dir_all(&rec).unwrap();
    fs::write(rec.join("REC0001.wav"), vec![7u8; 4096]).unwrap();
    let backup = env.dir.path().join("Backup");
    let b = s(&backup);

    env.ok(&["--pen", s(&pen), "recordings", "--dir", b, "backup"]);
    let out = env.ok(&["--pen", s(&pen), "recordings", "--dir", b, "list"]);
    assert!(out.contains("backed up") && !out.contains("NEW"), "{out}");

    fs::remove_file(rec.join("REC0001.wav")).unwrap();
    let out = env.ok(&["--pen", s(&pen), "recordings", "--dir", b, "list"]);
    assert!(out.contains("No longer on the pen (1)") && out.contains("record/REC0001.wav"), "{out}");
    env.ok(&["--pen", s(&pen), "recordings", "--dir", b, "restore"]);
    assert_eq!(fs::read(rec.join("REC0001.wav")).unwrap(), vec![7u8; 4096]);
}

#[test]
fn keeps_logs_in_otter_home() {
    let env = Env::new();
    let pen = env.pen();
    env.ok(&["--pen", s(&pen), "list"]);
    let log = env.home().join("cache").join("logs").join("otter.log");
    assert!(log.is_file(), "no log at {}", log.display());
}
