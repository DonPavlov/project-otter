//! Runs the `otter` binary against fake pens in temp folders, offline and away from the user's
//! own config, cache and logs (OTTER_HOME), on every platform the release is built for.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[allow(dead_code)]
#[path = "../src/testserver.rs"]
mod testserver;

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
        self.run_env(args, &[])
    }

    /// Like `run`, with extra variables; localhost stays reachable when NO_PROXY is among them.
    fn run_env(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_otter"))
            .args(args)
            .env("OTTER_HOME", self.home())
            // Never mount, adopt or repair a real pen that happens to be plugged in.
            .env("OTTER_NO_AUTOMOUNT", "1")
            // Any server request fails at once instead of reaching the internet.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("GITHUB_TOKEN")
            .envs(vars.iter().copied())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        self.ok_env(args, &[])
    }

    fn ok_env(&self, args: &[&str], vars: &[(&str, &str)]) -> String {
        let out = self.run_env(args, vars);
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

/// A .gme with the header fields Otter reads: product id at 0x14, version date after the banner.
fn gme(id: u32, date: &str) -> Vec<u8> {
    let mut b = vec![0u8; 4096];
    b[0x14..0x18].copy_from_slice(&id.to_le_bytes());
    let h = format!("1CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.10.0901{date}GERMAN");
    b[0x20..0x20 + h.len()].copy_from_slice(h.as_bytes());
    let sum = b.iter().fold(0u32, |s, &x| s.wrapping_add(x as u32));
    b.extend(sum.to_le_bytes());
    b
}

/// A fake tiptoi pen in `<dir>/<name>` with a binary .tiptoi.log (serial, firmware, language, build).
fn tiptoi_pen_with(env: &Env, name: &str, log: [&str; 4], titles: &[(&str, u32, &str)]) -> PathBuf {
    let root = env.dir.path().join(name);
    fs::create_dir_all(&root).unwrap();
    let mut data = Vec::new();
    for v in log {
        let mut r = v.as_bytes().to_vec();
        r.resize(16, 0xFF);
        data.extend(r);
    }
    fs::write(root.join(".tiptoi.log"), data).unwrap();
    for (file, id, date) in titles {
        fs::write(root.join(file), gme(*id, date)).unwrap();
    }
    root
}

fn tiptoi_pen(env: &Env) -> PathBuf {
    tiptoi_pen_with(env, "tiptoi", ["SER123", "6GE020", "GERMAN", "3202N"], &[("Weltkarte.gme", 57, "20130417")])
}

#[test]
fn tiptoi_info_list_backup_remove() {
    let env = Env::new();
    let pen = tiptoi_pen(&env);
    let out = env.ok(&["--pen", s(&pen), "tiptoi", "info"]);
    assert!(out.contains("SER123") && out.contains("6GE020") && out.contains("Titles:    1"), "{out}");
    let out = env.ok(&["--pen", s(&pen), "tiptoi", "list"]);
    assert!(out.contains("20130417") && out.contains("Weltkarte.gme"), "{out}");

    let b = env.dir.path().join("bk");
    let out = env.ok(&["--pen", s(&pen), "tiptoi", "backup", "--dir", s(&b)]);
    assert!(out.contains("backup:"), "{out}");
    assert!(b.join("SER123").is_dir());

    let out = env.run(&["--pen", s(&pen), "tiptoi", "remove", "Weltkarte"]);
    assert!(!out.status.success() && pen.join("Weltkarte.gme").exists(), "needs --yes");
    env.ok(&["--pen", s(&pen), "tiptoi", "remove", "57", "--yes"]);
    assert!(!pen.join("Weltkarte.gme").exists());
}

#[test]
fn bookii_command_on_tiptoi_pen_gives_hint() {
    let env = Env::new();
    let pen = tiptoi_pen(&env);
    let out = env.run(&["--pen", s(&pen), "info"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("is a tiptoi pen"), "{err}");
}

#[test]
fn tiptoi_catalog_update_add_clean_restore_firmware() {
    let srv = testserver::Server::start();
    let fw: Vec<u8> = (0..=255u8).collect();
    let fw_sum: u32 = fw.iter().map(|&b| b as u32).sum();
    srv.put(
        "/tiptoi.csv",
        format!(
            "CSV file version,Firmware version,Firmware checksum,Firmware download address\r\n\
             26092403,6GE027,{fw_sum},{}\r\n\
             Items._id,Items._version,Items._url,Items._fileName\r\n\
             57,20141105,{},Weltkarte\r\n\
             68,20190101,{},QuizSport\r\n\
             68,20210505,{},WissenQuizzenDinosaurier\r\n\
             810,20201010,{},WWW_Wald\r\n",
            srv.url("/Update6E.upd"),
            srv.url("/Weltkarte.gme"),
            srv.url("/QuizSport.gme"),
            srv.url("/WissenQuizzenDinosaurier.gme"),
            srv.url("/WWW_Wald.gme"),
        )
        .as_bytes(),
    );
    srv.put("/Weltkarte.gme", &gme(57, "20141105"));
    srv.put("/QuizSport.gme", &gme(68, "20190101"));
    srv.put("/WissenQuizzenDinosaurier.gme", &gme(68, "20210505"));
    srv.put("/WWW_Wald.gme", &gme(810, "20201010"));
    srv.put("/Update6E.upd", &fw);

    let csv_url = srv.url("/tiptoi.csv");
    let vars = [
        ("NO_PROXY", "127.0.0.1,localhost"),
        ("OTTER_TIPTOI_CATALOG_URL", csv_url.as_str()),
    ];
    let env = Env::new();
    let ok = |args: &[&str]| env.ok_env(args, &vars);

    let out = ok(&["tiptoi", "catalog", "wieso"]);
    assert!(out.contains("WWW_Wald") && out.contains("1 title(s)"), "{out}");

    let pen = tiptoi_pen_with(
        &env,
        "tiptoi",
        ["SER_R3", "N0038MT", "GERMAN", "3202N"],
        &[("Weltkarte.gme", 57, "20130417"), ("QuizSport.gme", 68, "20190101")],
    );
    // Same title (unique id 57) under another name: replaced, not kept next to the update.
    fs::write(pen.join("WK_copy.gme"), gme(57, "20130417")).unwrap();
    fs::create_dir_all(pen.join(".Spotlight-V100")).unwrap();
    fs::write(pen.join(".Spotlight-V100/Store-V2"), b"x").unwrap();
    fs::write(pen.join("._Weltkarte.gme"), b"x").unwrap();
    fs::write(pen.join("leftover.gme.part"), b"x").unwrap();
    let p = s(&pen);

    let out = ok(&["--pen", p, "tiptoi", "list"]);
    let line = |name: &str| out.lines().find(|l| l.contains(name)).unwrap_or_default().to_string();
    assert!(line("Weltkarte.gme").contains("update available"), "{out}");
    // Shares id 68 with a newer title; must not be offered that one.
    assert!(line("QuizSport.gme").contains("up to date"), "{out}");

    let out = ok(&["--pen", p, "tiptoi", "update"]);
    assert!(out.contains("installed Weltkarte.gme") && !out.contains("Dinosaurier"), "{out}");
    assert_eq!(out.matches("installed Weltkarte.gme").count(), 1, "{out}");
    assert_eq!(fs::read(pen.join("Weltkarte.gme")).unwrap(), gme(57, "20141105"));
    assert!(!pen.join("WK_copy.gme").exists(), "old copy left behind");

    ok(&["--pen", p, "tiptoi", "add", "WWW_Wald"]);
    assert_eq!(fs::read(pen.join("WWW_Wald.gme")).unwrap(), gme(810, "20201010"));

    // Damaged titles: a cut-off catalog title comes back, a broken unknown one only goes on --delete.
    let full = fs::read(pen.join("WWW_Wald.gme")).unwrap();
    fs::write(pen.join("WWW_Wald.gme"), &full[..full.len() - 100]).unwrap();
    let mut own = gme(4242, "20200101");
    own[3000] ^= 0xFF;
    fs::write(pen.join("Mine.gme"), &own).unwrap();
    let out = ok(&["--pen", p, "tiptoi", "check"]);
    assert!(out.contains("damaged  WWW_Wald.gme") && out.contains("damaged  Mine.gme") && out.contains("2 damaged title(s) left"), "{out}");
    let out = ok(&["--pen", p, "tiptoi", "check", "--redownload"]);
    assert!(out.contains("installed WWW_Wald.gme") && out.contains("1 damaged title(s) left"), "{out}");
    assert_eq!(fs::read(pen.join("WWW_Wald.gme")).unwrap(), full);
    ok(&["--pen", p, "tiptoi", "check", "--redownload", "--delete"]);
    assert!(!pen.join("Mine.gme").exists());
    assert!(ok(&["--pen", p, "tiptoi", "check"]).contains("are fine"));

    let bad = env.dir.path().join("bad.gme");
    fs::write(&bad, vec![0u8; 4096]).unwrap();
    assert!(!env.run_env(&["--pen", p, "tiptoi", "import", s(&bad)], &vars).status.success());
    assert!(!pen.join("bad.gme").exists());

    let out = ok(&["--pen", p, "tiptoi", "clean", "--yes"]);
    assert!(out.contains("removed 3 item(s)"), "{out}");
    assert!(pen.join("Weltkarte.gme").is_file() && pen.join(".tiptoi.log").is_file());

    let bk = env.dir.path().join("bk");
    ok(&["--pen", p, "tiptoi", "backup", "--dir", s(&bk)]);
    ok(&["--pen", p, "tiptoi", "remove", "WWW_Wald", "--yes"]);
    let snap = fs::read_dir(bk.join("SER_R3")).unwrap().flatten().next().unwrap().path();
    let out = ok(&["--pen", p, "tiptoi", "restore", s(&snap)]);
    assert!(out.contains("WWW_Wald.gme") && pen.join("WWW_Wald.gme").is_file(), "{out}");

    // Rev 3 hardware is never offered the Rev 12 firmware.
    let out = ok(&["--pen", p, "tiptoi", "firmware", "--install"]);
    assert!(out.contains("not compatible"), "{out}");
    assert!(!fs::read_dir(&pen).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "upd")));

    let r12 = tiptoi_pen_with(&env, "tiptoi12", ["SER_R12", "6GE020", "GERMAN", "AK3750C"], &[]);
    let out = ok(&["--pen", s(&r12), "tiptoi", "firmware", "--install"]);
    assert!(out.contains("staged Update6E.upd"), "{out}");
    assert_eq!(fs::read(r12.join("Update6E.upd")).unwrap(), fw);
}
