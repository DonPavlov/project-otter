//! The real app window, headless (egui_kittest reads it through AccessKit): fake pens in temp
//! folders, catalogs from a local server, no screen, no network, never a real pen.
//! Each test reruns itself in a child process, so environment and UI language stay its own.

use super::*;
use crate::testserver::Server;
use egui_kittest::Harness;
use egui::accesskit::Role;
use egui_kittest::kittest::{By, Node, Queryable};

type App = Harness<'static, OtterApp>;

/// True in the child that runs the test body; in the parent, runs the child and checks it.
fn isolated(name: &str) -> bool {
    if std::env::var_os("OTTER_GUI_CHILD").is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("gui::tests::{name}"), "--exact", "--nocapture", "--test-threads=1"])
        .env("OTTER_GUI_CHILD", "1")
        .output()
        .unwrap();
    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && log.contains("1 passed"), "{name} failed:\n{log}");
    false
}

struct Fixture {
    dir: tempfile::TempDir,
    srv: Server,
}

impl Fixture {
    /// Temp OTTER_HOME, fake mounts and a local tiptoi catalog; only ever called in the child.
    fn new(mounts: &[&str]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let srv = Server::start();
        let f = Fixture { dir, srv };
        let csv = format!(
            "CSV file version,Firmware version,Firmware checksum,Firmware download address\r\n\
             26092403,6GE027,0,{}\r\n\
             Items._id,Items._version,Items._url,Items._fileName\r\n\
             57,20141105,{},Weltkarte\r\n\
             68,20190101,{},QuizSport\r\n\
             901,20220202,{},Grimms_Märchen\r\n\
             810,20201010,{},WWW_Wald\r\n",
            f.srv.url("/Update6E.upd"),
            f.srv.url("/Weltkarte.gme"),
            f.srv.url("/QuizSport.gme"),
            f.srv.url("/Grimms_M%C3%A4rchen.gme"),
            f.srv.url("/WWW_Wald.gme"),
        );
        // Latin-1, like the vendor's file.
        let latin1: Vec<u8> = csv.chars().map(|c| c as u32 as u8).collect();
        f.srv.put("/tiptoi.csv", &latin1);
        // The service page lists Weltkarte as article 00057; its cover is solid magenta.
        f.srv.put("/portal.html", br#"<a href="http://x/tiptoi_Audiodateien/W/Weltkarte_00057">Weltkarte</a>"#);
        f.srv.put("/covers/00057.jpg", &test_cover());
        for (path, id, date) in [("Weltkarte", 57, "20141105"), ("QuizSport", 68, "20190101"), ("WWW_Wald", 810, "20201010")] {
            f.srv.put(&format!("/{path}.gme"), &gme(id, date));
        }
        let mounts: Vec<PathBuf> = mounts.iter().map(|m| f.path(m)).collect();
        for m in &mounts {
            fs::create_dir_all(m).unwrap();
        }
        // Safe: the child runs this one test and sets these before any thread reads them.
        unsafe {
            std::env::set_var("OTTER_HOME", f.path("home"));
            std::env::set_var("OTTER_NO_AUTOMOUNT", "1");
            std::env::set_var("OTTER_MOUNTS", std::env::join_paths(&mounts).unwrap());
            std::env::set_var("OTTER_TIPTOI_CATALOG_URL", f.srv.url("/tiptoi.csv"));
            std::env::set_var("OTTER_TIPTOI_PORTAL_URL", f.srv.url("/portal.html"));
            std::env::set_var("OTTER_TIPTOI_COVER_URL", f.srv.url("/covers"));
            // Everything but the local server goes to a dead proxy: the test never leaves the machine.
            for v in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
                std::env::set_var(v, "http://127.0.0.1:9");
            }
            std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
            std::env::set_var("no_proxy", "127.0.0.1,localhost");
        }
        f.seed_bookii_catalog();
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// Today's BOOKii catalog in the daily cache, so the app never asks the publishers.
    fn seed_bookii_catalog(&self) {
        let media = |mid: i64, title: &str| {
            serde_json::from_value::<crate::api::Media>(serde_json::json!({"mid": mid, "title": title, "bookAreaCode": "de", "publisher": {"publisherId": 1, "name": "Test"}})).unwrap()
        };
        let versions: BTreeMap<String, i64> = [("9540".into(), 5), ("7777".into(), 2)].into();
        let medias = vec![media(9540, "Drachen"), media(7777, "Ritterburg")];
        let cache = self.path("home/cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("catalog.json"), serde_json::to_vec(&(versions, medias)).unwrap()).unwrap();
    }

    /// A BOOKii pen with two books, like the CLI tests'.
    fn bookii_pen(&self, rel: &str) -> PathBuf {
        self.bookii_pen_with(rel, "TEST01", &[("09540", "Drachen"), ("01234", "Bauernhof")])
    }

    fn bookii_pen_with(&self, rel: &str, id: &str, books: &[(&str, &str)]) -> PathBuf {
        let root = self.path(rel);
        fs::create_dir_all(root.join("configure")).unwrap();
        fs::create_dir_all(root.join("book")).unwrap();
        fs::write(root.join("configure/settings.ini"), format!("firmwareVersion=12\r\nImageVersion=7\r\nPenId={id}\r\n")).unwrap();
        for &(mid, name) in books {
            fs::write(root.join(format!("book/{mid}_de.kii")), vec![1u8; 2048]).unwrap();
            fs::write(root.join(format!("book/{mid}_de.txt")), format!("Name: {name}\r\nPublisher: Test\r\nBook Version: 3\r\n")).unwrap();
        }
        root
    }

    /// A tiptoi pen with an outdated Weltkarte and a current QuizSport.
    fn tiptoi_pen(&self, rel: &str) -> PathBuf {
        let root = self.path(rel);
        fs::create_dir_all(&root).unwrap();
        let mut log = Vec::new();
        for v in ["SER00001", "6GE020", "GERMAN", "3202N"] {
            let mut r = v.as_bytes().to_vec();
            r.resize(16, 0xFF);
            log.extend(r);
        }
        fs::write(root.join(".tiptoi.log"), log).unwrap();
        fs::write(root.join("Weltkarte.gme"), gme(57, "20130417")).unwrap();
        fs::write(root.join("QuizSport.gme"), gme(68, "20190101")).unwrap();
        root
    }

    fn app(&self, pen: Option<PathBuf>, store: &str, lang: &str) -> App {
        let cfg = AppConfig {
            update_url: String::new(),
            auto_check_app_update: false,
            include_kondoo: false,
            error_reports: Some(false),
            recordings_dir: Some(self.path("recordings")),
            tiptoi_backup_dir: Some(self.path("backups")),
            store: store.into(),
            language: lang.into(),
            ..AppConfig::default()
        };
        let mut h = Harness::builder()
            .with_size(egui::vec2(1280.0, 820.0))
            .build_eframe(move |cc| OtterApp::new(cc, cfg, pen));
        h.run_steps(2);
        h
    }
}

use std::fs;

fn gme(id: u32, date: &str) -> Vec<u8> {
    let mut b = vec![0u8; 4096];
    b[0x14..0x18].copy_from_slice(&id.to_le_bytes());
    let h = format!("1CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.10.0901{date}GERMAN");
    b[0x20..0x20 + h.len()].copy_from_slice(h.as_bytes());
    let sum = b.iter().fold(0u32, |s, &x| s.wrapping_add(x as u32));
    b.extend(sum.to_le_bytes());
    b
}

fn test_cover() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(52, 44, image::Rgb([255, 0, 255]));
    let mut jpg = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg)
        .unwrap();
    jpg
}

fn labels(h: &App) -> Vec<String> {
    h.query_all(By::new().predicate(|_| true).include_labels())
        .filter_map(|n| if n.role() == Role::Label { n.value() } else { n.label() })
        .filter(|l| !l.trim().is_empty())
        .collect()
}

fn find<'a>(h: &'a App, text: &'a str) -> Option<Node<'a>> {
    h.query_all_by_label_contains(text).next()
}

/// Steps the app until `cond` holds (the worker runs on its own threads), or fails with what is shown.
fn wait(h: &mut App, what: &str, cond: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        h.step();
        if cond(h) {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}; on screen: {:?}", labels(h));
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn wait_text(h: &mut App, text: &str) {
    wait(h, &format!("{text:?}"), |h| find(h, text).is_some());
}

fn gone(h: &mut App, text: &str) {
    wait(h, &format!("{text:?} to disappear"), |h| find(h, text).is_none());
}

/// Clicks like a mouse at the widget's centre, so frames and cards that sense clicks work too.
fn click(h: &mut App, text: &str) {
    wait_text(h, text);
    find(h, text).unwrap().simulate_click();
    h.run_steps(3);
}

fn click_exact(h: &mut App, text: &str) {
    wait(h, &format!("{text:?}"), |h| h.query_all_by_label(text).next().is_some());
    h.query_all_by_label(text).next().unwrap().simulate_click();
    h.run_steps(3);
}

/// Types into the `nth` text field on screen (egui gives hint texts no accessible name).
fn type_into(h: &mut App, nth: usize, text: &str) {
    wait(h, "a text field", |h| h.query_all_by_role(Role::TextInput).nth(nth).is_some());
    h.query_all_by_role(Role::TextInput).nth(nth).unwrap().type_text(text);
    h.run_steps(3);
}

#[test]
fn bookii_pen_catalog_search_and_views() {
    if !isolated("bookii_pen_catalog_search_and_views") {
        return;
    }
    let f = Fixture::new(&[]);
    let pen = f.bookii_pen("PEN");
    let mut h = f.app(Some(pen), "bookii", "en");

    wait_text(&mut h, "On Pen");
    wait_text(&mut h, "Bauernhof");
    wait_text(&mut h, "Drachen");

    click(&mut h, "All Catalogs");
    wait_text(&mut h, "Ritterburg");
    click_exact(&mut h, "List");
    wait_text(&mut h, "Ritterburg");
    click_exact(&mut h, "Grid");

    click(&mut h, "tiptoi");
    wait_text(&mut h, "tiptoi catalog");
    click(&mut h, "BOOKii");
    wait_text(&mut h, "All Catalogs");
}

#[test]
fn tiptoi_update_flow_in_german() {
    if !isolated("tiptoi_update_flow_in_german") {
        return;
    }
    let f = Fixture::new(&[]);
    let pen = f.tiptoi_pen("tiptoi");
    let mut h = f.app(Some(pen.clone()), "tiptoi", "de");

    wait_text(&mut h, "Mein Stift");
    wait_text(&mut h, "Weltkarte");
    wait_text(&mut h, "1 Update");
    wait_text(&mut h, "Neu: 2014-11-05");
    // Cover from the service page's article number, downloaded and turned into a texture.
    wait(&mut h, "the Weltkarte cover", |h| h.state().covers.loaded("tiptoi-00057"));
    assert!(!h.state().covers.loaded("tiptoi-"), "titles without an article number get no download");

    // The badge points at the button: a click makes "Update all" blink, nothing else.
    click(&mut h, "1 Update");
    wait_text(&mut h, "Alle aktualisieren (1)");

    click_exact(&mut h, "Aktualisieren");
    wait(&mut h, "Weltkarte written", |_| fs::read(pen.join("Weltkarte.gme")).is_ok_and(|b| b == gme(57, "20141105")));
    gone(&mut h, "1 Update");
    gone(&mut h, "Neu: 2014-11-05");
    assert_eq!(fs::read(pen.join("QuizSport.gme")).unwrap(), gme(68, "20190101"), "untouched");

    // Umlauts: "maerchen" finds "Märchen".
    click(&mut h, "tiptoi-Katalog");
    wait_text(&mut h, "WWW Wald");
    wait_text(&mut h, "Grimms Märchen");
    type_into(&mut h, 0, "maerchen");
    wait_text(&mut h, "Grimms Märchen");
    gone(&mut h, "WWW Wald");
}

#[test]
fn two_pens_switch_and_language() {
    if !isolated("two_pens_switch_and_language") {
        return;
    }
    let f = Fixture::new(&["PEN", "tiptoi"]);
    f.bookii_pen("PEN");
    f.tiptoi_pen("tiptoi");
    let mut h = f.app(None, "bookii", "en");

    wait_text(&mut h, "CONNECTED PENS");
    wait_text(&mut h, "Bauernhof");
    click(&mut h, "SER00001");
    wait_text(&mut h, "My pen");
    wait_text(&mut h, "Weltkarte");
    click(&mut h, "TEST01");
    wait_text(&mut h, "Bauernhof");

    click(&mut h, "Device & Updates");
    click_exact(&mut h, "Deutsch");
    wait_text(&mut h, "Auf dem Stift");
    let saved = fs::read_to_string(f.path("home/config/config.json")).unwrap_or_default();
    assert!(saved.contains("\"language\": \"de\"") || saved.contains("\"language\":\"de\""), "{saved}");
}

#[test]
fn fake_mounts_never_include_real_drives() {
    if !isolated("fake_mounts_never_include_real_drives") {
        return;
    }
    let f = Fixture::new(&["PEN", "empty"]);
    f.bookii_pen("PEN");
    assert_eq!(crate::pen::Pen::detect_all(), vec![f.path("PEN")]);
    assert!(crate::tiptoi::TiptoiPen::detect_all().is_empty());
}

#[test]
fn second_bookii_pen_stays_chosen_after_rescan() {
    if !isolated("second_bookii_pen_stays_chosen_after_rescan") {
        return;
    }
    let f = Fixture::new(&["PEN", "PEN2"]);
    f.bookii_pen("PEN");
    f.bookii_pen_with("PEN2", "TEST02", &[("05555", "Zirkus")]);
    let mut h = f.app(None, "bookii", "en");

    wait_text(&mut h, "Bauernhof");
    click(&mut h, "BOOKii TEST02");
    wait_text(&mut h, "Zirkus");
    gone(&mut h, "Bauernhof");
    click_exact(&mut h, "Rescan");
    // A few pen polls later, still the pen the user picked.
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        h.step();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(find(&h, "Zirkus").is_some() && find(&h, "Bauernhof").is_none(), "{:?}", labels(&h));
}

#[test]
fn both_pen_families_at_start_keep_the_saved_store() {
    if !isolated("both_pen_families_at_start_keep_the_saved_store") {
        return;
    }
    let f = Fixture::new(&["PEN", "tiptoi"]);
    f.bookii_pen("PEN");
    f.tiptoi_pen("tiptoi");
    let mut h = f.app(None, "bookii", "en");

    wait_text(&mut h, "Bauernhof");
    wait_text(&mut h, "SER00001");
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        h.step();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(find(&h, "All Catalogs").is_some() && find(&h, "My pen").is_none(), "switched store: {:?}", labels(&h));
}

#[test]
fn damaged_titles_are_found_downloaded_again_or_deleted() {
    if !isolated("damaged_titles_are_found_downloaded_again_or_deleted") {
        return;
    }
    let f = Fixture::new(&[]);
    let pen = f.tiptoi_pen("tiptoi");
    // Cut off in the middle of a copy, and a broken title of the user's own.
    let full = gme(810, "20201010");
    fs::write(pen.join("WWW_Wald.gme"), &full[..full.len() - 100]).unwrap();
    let mut own = gme(4242, "20200101");
    own[3000] ^= 0xFF;
    fs::write(pen.join("Mine.gme"), &own).unwrap();
    let mut h = f.app(Some(pen.clone()), "tiptoi", "de");

    wait_text(&mut h, "WWW Wald");
    assert!(find(&h, "Beschädigt").is_none(), "only a check marks titles damaged");
    click_exact(&mut h, "Titel prüfen");
    wait_text(&mut h, "2 beschädigte Titel");
    wait(&mut h, "two damaged pills", |h| h.query_all_by_label("Beschädigt").count() == 2);
    // The list never empties while a job's result comes in (it used to flicker).
    assert!(find(&h, "Noch keine Titel").is_none(), "{:?}", labels(&h));

    click(&mut h, "Alle neu laden (1)");
    wait(&mut h, "WWW_Wald written again", |_| fs::read(pen.join("WWW_Wald.gme")).is_ok_and(|b| b == full));
    wait(&mut h, "one damaged title left", |h| h.query_all_by_label("Beschädigt").count() == 1);
    wait_text(&mut h, "1 beschädigter Titel");
    assert!(find(&h, "Alle neu laden").is_none(), "Mine is not in the catalog");

    // The rest goes the normal way: Löschen, then confirm.
    let deletes: Vec<_> = h.query_all_by_label("Löschen").collect();
    assert_eq!(deletes.len(), 4, "one per title: {:?}", labels(&h));
    drop(deletes);
    // Titles are sorted by file name: Mine, QuizSport, WWW_Wald, Weltkarte.
    h.query_all_by_label("Löschen").next().unwrap().simulate_click();
    h.run_steps(3);
    click_exact(&mut h, "Ja, löschen");
    wait(&mut h, "Mine deleted", |_| !pen.join("Mine.gme").exists());
    gone(&mut h, "Beschädigt");
    gone(&mut h, "beschädigter Titel");
    assert!(pen.join("Weltkarte.gme").is_file() && pen.join("QuizSport.gme").is_file());
}
