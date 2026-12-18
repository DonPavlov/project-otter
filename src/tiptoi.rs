//! tiptoi pens: detection, catalog, `.gme` titles, backups and firmware staging.
//!
//! Pen layout: FAT volume labelled `tiptoi` with `<title>.gme` files in the root, `.tiptoi.log`
//! (0x00/0xFF-delimited tokens: serial, firmware, language, mcu) and, for firmware updates, a
//! generation-specific `.upd` file (`Update6E.upd`, `Update3202MT.upd`, etc.). Public catalog:
//! `https://cdn.ravensburger.de/db/tiptoi.csv` (Latin-1); `Items._id` equals the `u32` at `.gme`
//! offset `0x14`, and `Items._version` equals the `YYYYMMDD` date in the header at `0x20`.

use crate::checksum;
use crate::search::fold;
use crate::progress::{Phase, ProgressSink, TaskId};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const CATALOG_URL: &str = "https://cdn.ravensburger.de/db/tiptoi.csv";
/// Public audio-files service page; only read for article numbers (covers).
pub const PORTAL_URL: &str = "https://service.ravensburger.de/tiptoi%C2%AE/tiptoi%C2%AE_Audiodateien";
pub const COVER_URL: &str = "https://ravensburger.cloud/images/produktseiten/520x445";

const MAX_FIRMWARE_BYTES: u64 = 64 * 1024 * 1024;
const PROTECTED_STEMS: [&str; 3] = ["system", "songs", "stories"];
const SKIP_IN_BACKUP: [&str; 5] = [
    ".Spotlight-V100",
    ".fseventsd",
    ".Trashes",
    ".Trash-1000",
    "System Volume Information",
];

// ---------------------------------------------------------------- catalog

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Product {
    pub id: u32,
    /// `YYYYMMDD` of the `.gme` file.
    pub version: String,
    pub url: String,
    pub name: String,
}

impl Product {
    pub fn file_name(&self) -> String {
        format!("{}.gme", self.name)
    }

    pub fn is_create(&self) -> bool {
        let lower = self.name.to_lowercase();
        lower.starts_with("create") || lower.contains("_create_") || lower.contains(" create ")
    }

    pub fn category(&self) -> &'static str {
        category_of(&self.name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Firmware {
    pub version: String,
    pub checksum: u64,
    pub url: String,
}

impl Firmware {
    /// Numeric build suffix (last 3 chars after stripping `MT`, e.g. `6GE027` -> 27).
    pub fn build_number(&self) -> Option<u32> {
        parse_fw_number(&self.version)
    }

    /// Pen revision implied by the catalog firmware string or URL (`REV12` for `6GE*`).
    pub fn revision(&self) -> PenRev {
        if self.url.contains("REV12") || self.version.starts_with('6') && self.version.contains("GE")
        {
            PenRev::Rev12
        } else if self.url.contains("REV14") || self.version.starts_with('7') {
            PenRev::Rev14
        } else {
            PenRev::Unknown
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub firmware: Option<Firmware>,
    pub products: Vec<Product>,
}

impl Catalog {
    /// Returns a product by `Items._id` only when that ID is unique across the catalog.
    /// IDs 53, 68, 91, and 92 are shared by multiple products in `tiptoi.csv`.
    pub fn by_unique_id(&self, id: u32) -> Option<&Product> {
        let mut hit = None;
        for p in &self.products {
            if p.id == id {
                if hit.is_some() {
                    return None;
                }
                hit = Some(p);
            }
        }
        hit
    }

    /// Matches an installed `.gme` to its catalog product: case-insensitive filename stem first,
    /// then unique `Items._id` fallback so shared OID IDs never cross-match wrong titles.
    pub fn match_installed(&self, inst: &Installed) -> Option<&Product> {
        let stem = inst.stem().to_lowercase();
        if let Some(p) = self.products.iter().find(|p| {
            p.name.to_lowercase() == stem || url_basename(&p.url).to_lowercase() == stem
        }) {
            return Some(p);
        }
        inst.id().and_then(|id| self.by_unique_id(id))
    }

    /// Titles whose name contains every word of `text` (umlauts may be typed any way).
    pub fn search(&self, text: &str) -> Vec<&Product> {
        self.products
            .iter()
            .filter(|p| crate::search::matches(text, &haystack(&p.name)))
            .collect()
    }
}

/// A rough category from the catalog file name alone.
pub fn category_of(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let has = |w: &str| n.contains(w);
    use crate::lang::t;
    if n.starts_with("create") || has(" create ") || has("_create_") {
        "CREATE"
    } else if n.starts_with("www") {
        t("Non-fiction (WWW)", "Sachwissen (WWW)")
    } else if has("puzzle") {
        "Puzzles"
    } else if has("quiz") {
        t("Quizzes", "Quiz")
    } else if has("lern") || n.starts_with("lsw") {
        t("Learning", "Lernen")
    } else if has("weltkarte") || has("weltatlas") || has("globus") {
        t("Atlas & globe", "Atlas & Globus")
    } else if has("starter") {
        t("Starter sets", "Startersets")
    } else {
        t("Books & games", "Bücher & Spiele")
    }
}

/// What a query is matched against: folded words, the same run together, and the
/// spelled-out series for "WWW" titles.
fn haystack(name: &str) -> String {
    let f = fold(name);
    let compact: String = f.split_whitespace().collect();
    if compact.starts_with("www") {
        format!("{f} {compact} wieso weshalb warum")
    } else {
        format!("{f} {compact}")
    }
}

/// Words that tell titles apart: no brand, filler or article numbers.
fn title_words(name: &str) -> Vec<String> {
    const SKIP: [&str; 21] = [
        "tiptoi", "audiodatei", "audiodateien", "und", "rl", "der", "die", "das", "mit", "im", "in",
        "des", "dem", "den", "ein", "eine", "am", "zum", "zur", "auf", "set",
    ];
    let mut w: Vec<String> = fold(name)
        .split_whitespace()
        .filter(|x| !SKIP.contains(x) && !(x.len() == 5 && x.bytes().all(|b| b.is_ascii_digit())))
        .map(str::to_string)
        .collect();
    if w.first().is_some_and(|x| x == "www") {
        w.splice(0..1, ["wieso", "weshalb", "warum"].map(String::from));
    }
    w
}

/// Same word, or a short inflection of it ("puzzle"/"puzzles").
fn word_close(a: &str, b: &str) -> bool {
    let (s, l) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    s == l
        || (s.len() >= 5
            && l.starts_with(s)
            && l.len() - s.len() <= 2
            && l[s.len()..].bytes().all(|b| b.is_ascii_alphabetic()))
}

/// Article numbers by title, read from the public audio-files service page; used for covers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Articles {
    entries: Vec<(Vec<String>, String)>,
}

impl Articles {
    /// The article for a catalog title: same words, or the page title with the fewest extra
    /// words that contains them all. Ambiguous matches give none (no cover beats a wrong one).
    pub fn for_title(&self, name: &str) -> Option<&str> {
        let want = title_words(name);
        if want.is_empty() {
            return None;
        }
        if let Some((_, a)) = self.entries.iter().find(|(w, _)| *w == want) {
            return Some(a);
        }
        let mut best: Option<(usize, &str)> = None;
        let mut tie = false;
        for (words, art) in &self.entries {
            if !want.iter().all(|x| words.iter().any(|y| word_close(x, y))) {
                continue;
            }
            let extra = words.len().saturating_sub(want.len());
            match best {
                Some((e, a)) if e == extra && a != art => tie = true,
                Some((e, _)) if e <= extra => {}
                _ => {
                    best = Some((extra, art));
                    tie = false;
                }
            }
        }
        if tie { None } else { best.map(|(_, a)| a) }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Links on the service page end in `<title>_<5-digit article>`.
pub fn parse_articles(html: &str) -> Articles {
    let mut out = Articles::default();
    for chunk in html.split("href=\"").skip(1) {
        let link = chunk.split('"').next().unwrap_or("");
        if !link.contains("Audiodateien/") {
            continue;
        }
        let last = percent_decode(link.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
        let Some((title, art)) = last.rsplit_once('_') else {
            continue;
        };
        if art.len() != 5 || !art.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let words = title_words(title);
        if !words.is_empty() && !out.entries.iter().any(|(w, _)| *w == words) {
            out.entries.push((words, art.to_string()));
        }
    }
    out
}

pub async fn load_articles(client: &reqwest::Client, refresh: bool) -> Result<Articles> {
    let url = std::env::var("OTTER_TIPTOI_PORTAL_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| PORTAL_URL.to_string());
    if !catalog_url_allowed(&url) {
        bail!("refusing non-https URL: {url}");
    }
    crate::netcache::daily("tiptoi-articles", refresh, || async {
        let r = client
            .get(&url)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await?;
        if !r.status().is_success() {
            bail!("service page: HTTP {}", r.status());
        }
        let a = parse_articles(&r.text().await?);
        if a.len() == 0 {
            bail!("service page lists no titles");
        }
        Ok(a)
    })
    .await
}

pub fn cover_url(article: &str) -> String {
    let base = std::env::var("OTTER_TIPTOI_COVER_URL")
        .ok()
        .filter(|u| catalog_url_allowed(u))
        .unwrap_or_else(|| COVER_URL.into());
    format!("{}/{article}.jpg", base.trim_end_matches('/'))
}

pub fn is_safe_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '\0'])
}

pub fn is_protected_stem(stem: &str) -> bool {
    let lower = stem.trim().to_lowercase();
    PROTECTED_STEMS.contains(&lower.as_str())
}

pub fn is_inside_protected(path: &Path) -> bool {
    path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(is_protected_stem)
    })
}

fn url_basename(url: &str) -> String {
    let b = url.rsplit('/').next().unwrap_or("");
    let decoded = percent_decode(b);
    decoded
        .strip_suffix(".gme")
        .or_else(|| decoded.strip_suffix(".GME"))
        .unwrap_or(&decoded)
        .to_string()
}

fn hex(b: &u8) -> Option<u8> {
    (*b as char).to_digit(16).map(|d| d as u8)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1).and_then(hex), bytes.get(i + 2).and_then(hex))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes spaces and non-ASCII bytes in an HTTP URL without double-encoding existing `%XX`.
fn encode_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    let bytes = url.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() {
            out.push('%');
            out.push(bytes[i + 1] as char);
            out.push(bytes[i + 2] as char);
            i += 3;
        } else if b == b' ' || !(0x20..=0x7E).contains(&b) {
            out.push_str(&format!("%{b:02X}"));
            i += 1;
        } else {
            out.push(b as char);
            i += 1;
        }
    }
    out
}

fn catalog_url_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let test_override = ["OTTER_TIPTOI_CATALOG_URL", "OTTER_TIPTOI_PORTAL_URL", "OTTER_TIPTOI_COVER_URL"]
        .iter()
        .any(|v| std::env::var_os(v).is_some());
    test_override && (url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:"))
}

fn effective_catalog_url() -> String {
    std::env::var("OTTER_TIPTOI_CATALOG_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| CATALOG_URL.to_string())
}

/// The catalog is Latin-1; UTF-8 is taken as such, should the file ever change.
fn catalog_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

pub fn parse_catalog(text: &str) -> Catalog {
    let mut cat = Catalog::default();
    let mut rows = text.lines().map(|l| l.trim_end_matches('\r'));
    let mut in_items = false;
    while let Some(line) = rows.next() {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        if f.first() == Some(&"CSV file version") {
            if let Some(next) = rows.next() {
                let g: Vec<&str> = next.split(',').map(str::trim).collect();
                if g.len() >= 4 && catalog_url_allowed(g[3])
                    && let Ok(sum) = g[2].parse()
                {
                    cat.firmware = Some(Firmware {
                        version: g[1].into(),
                        checksum: sum,
                        url: g[3].into(),
                    });
                }
            }
            continue;
        }
        if f.first() == Some(&"Items._id") {
            in_items = true;
            continue;
        }
        if !in_items || f.len() != 4 || !f[2].to_lowercase().ends_with(".gme") {
            continue;
        }
        let Ok(id) = f[0].parse() else { continue };
        let name = if f[3].is_empty() {
            url_basename(f[2])
        } else {
            f[3].to_string()
        };
        if !is_safe_name(&name) || is_protected_stem(&name) || !catalog_url_allowed(f[2]) {
            continue;
        }
        cat.products.push(Product {
            id,
            version: f[1].into(),
            url: f[2].into(),
            name,
        });
    }
    cat.products.sort_by_key(|p| p.name.to_lowercase());
    cat
}

pub async fn load_catalog(client: &reqwest::Client, refresh: bool) -> Result<Catalog> {
    let url = effective_catalog_url();
    if !catalog_url_allowed(&url) {
        bail!("refusing non-https tiptoi catalog URL: {url}");
    }
    crate::netcache::daily("tiptoi-catalog", refresh, || async {
        let r = client
            .get(&url)
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await?;
        if !r.status().is_success() {
            bail!("tiptoi catalog: HTTP {}", r.status());
        }
        let bytes = r.bytes().await?;
        let cat = parse_catalog(&catalog_text(&bytes));
        if cat.products.is_empty() {
            bail!("tiptoi catalog is empty or has an unknown format");
        }
        Ok(cat)
    })
    .await
}

// ---------------------------------------------------------------- hardware & .tiptoi.log

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PenRev {
    Rev1,
    Rev2,
    Rev3,
    Rev4,
    Rev5,
    Rev6,
    Rev7,
    Rev8,
    Rev9,
    Rev10,
    Rev11,
    Rev12,
    Rev13,
    Rev14,
    Wlan,
    #[default]
    Unknown,
}

impl PenRev {
    /// Hardware revision from serial, firmware and build (`REV1`..`REV14`).
    pub fn detect(serial: &str, fw: &str, mcu: &str) -> Self {
        let mcu = if mcu.is_empty() { "3201" } else { mcu };
        let fw_first = fw.chars().next();
        let fw_lang = fw.chars().nth(1);
        let fw_third = fw.chars().nth(2);
        let has_pre = fw.contains("PRE");
        match mcu {
            "3201" => PenRev::Rev1,
            "3202N" => {
                if fw.ends_with("MT") {
                    PenRev::Rev3
                } else {
                    PenRev::Rev2
                }
            }
            "3203L" => match fw_first {
                Some('2') => {
                    if fw_lang == Some('G') && !has_pre {
                        PenRev::Rev5
                    } else {
                        PenRev::Rev4
                    }
                }
                Some('3') => {
                    if fw_lang == Some('G') && !has_pre {
                        PenRev::Rev6
                    } else {
                        PenRev::Rev11
                    }
                }
                Some('4') => match fw_third {
                    Some('N') => PenRev::Rev7,
                    Some('E') => PenRev::Rev8,
                    _ => PenRev::Unknown,
                },
                Some('5') => {
                    if fw_third == Some('N') {
                        PenRev::Rev9
                    } else if serial.starts_with('U') && (fw_third == Some('E') || has_pre) {
                        PenRev::Rev13
                    } else if fw_third == Some('E') && !serial.starts_with('U') {
                        PenRev::Rev10
                    } else {
                        PenRev::Unknown
                    }
                }
                _ => PenRev::Unknown,
            },
            "AK3750C" => match fw_first {
                Some('6') if fw_third == Some('E') => PenRev::Rev12,
                Some('7') if fw_third == Some('E') || has_pre => PenRev::Rev14,
                _ => PenRev::Unknown,
            },
            _ if mcu.to_uppercase().contains("WLAN") || fw.starts_with('v') => PenRev::Wlan,
            _ => PenRev::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PenRev::Rev1 => "Gen 1 (3201)",
            PenRev::Rev2 => "Gen 1 (3202N)",
            PenRev::Rev3 => "Gen 1/2 (3202N MT)",
            PenRev::Rev4 | PenRev::Rev5 | PenRev::Rev6 | PenRev::Rev11 => "Gen 2 (3203L)",
            PenRev::Rev7 | PenRev::Rev8 => "Gen 3 Player (4x CREATE)",
            PenRev::Rev9 | PenRev::Rev10 | PenRev::Rev13 => "Gen 3 (5x)",
            PenRev::Rev12 => "Gen 3/CREATE (6E AK3750C)",
            PenRev::Rev14 => "Gen 4 (7E AK3750C)",
            PenRev::Wlan => "Gen 4 WLAN",
            PenRev::Unknown => "Unknown revision",
        }
    }

    pub fn supports_create(self) -> bool {
        matches!(self, PenRev::Rev7 | PenRev::Rev8 | PenRev::Rev9 | PenRev::Rev10 | PenRev::Rev12)
    }

    /// Target `.upd` filename on the pen root expected by that revision's bootloader.
    pub fn firmware_target_file(self, language: &str) -> &'static str {
        let lang = PenLang::parse(language);
        match self {
            PenRev::Rev1 => "update.upd",
            PenRev::Rev2 => match lang {
                PenLang::French => "Update3202_fr.upd",
                PenLang::Dutch => "Update3202_nl.upd",
                PenLang::Italian => "Update3202_it.upd",
                _ => "Update3202.upd",
            },
            PenRev::Rev3 => match lang {
                PenLang::French => "Update3202MT_fr.upd",
                PenLang::Dutch => "Update3202MT_nl.upd",
                PenLang::Italian => "Update3202MT_it.upd",
                PenLang::Russia => "Update3202MT_ru.upd",
                _ => "Update3202MT.upd",
            },
            PenRev::Rev4 | PenRev::Rev5 | PenRev::Rev6 | PenRev::Rev11 => match lang {
                PenLang::French => "Update3203L_fr.upd",
                PenLang::Dutch => "Update3203L_nl.upd",
                PenLang::Italian => "Update3203L_it.upd",
                PenLang::Russia => "Update3203L_ru.upd",
                PenLang::English => "Update3203L_en.upd",
                _ => "Update3203L.upd",
            },
            PenRev::Rev7 => match lang {
                PenLang::French => "Update4N_fr.upd",
                PenLang::Dutch => "Update4N_nl.upd",
                PenLang::Italian => "Update4N_it.upd",
                PenLang::Russia => "Update4N_ru.upd",
                PenLang::English => "Update4N_en.upd",
                _ => "Update4N.upd",
            },
            PenRev::Rev8 => match lang {
                PenLang::French => "Update4E_fr.upd",
                PenLang::Dutch => "Update4E_nl.upd",
                PenLang::Italian => "Update4E_it.upd",
                PenLang::Russia => "Update4E_ru.upd",
                PenLang::English => "Update4E_en.upd",
                _ => "Update4E.upd",
            },
            PenRev::Rev9 => match lang {
                PenLang::French => "Update5N_fr.upd",
                PenLang::Dutch => "Update5N_nl.upd",
                PenLang::Italian => "Update5N_it.upd",
                PenLang::Russia => "Update5N_ru.upd",
                PenLang::English => "Update5N_en.upd",
                _ => "Update5N.upd",
            },
            PenRev::Rev10 | PenRev::Rev13 => match lang {
                PenLang::French => "Update5E_fr.upd",
                PenLang::Dutch => "Update5E_nl.upd",
                PenLang::Italian => "Update5E_it.upd",
                PenLang::Russia => "Update5E_ru.upd",
                PenLang::English => "Update5E_en.upd",
                _ => "Update5E.upd",
            },
            PenRev::Rev12 => match lang {
                PenLang::French => "Update6E_fr.upd",
                PenLang::Dutch => "Update6E_nl.upd",
                PenLang::Italian => "Update6E_it.upd",
                PenLang::Russia => "Update6E_ru.upd",
                PenLang::English => "Update6E_en.upd",
                _ => "Update6E.upd",
            },
            PenRev::Rev14 => match lang {
                PenLang::French => "Update7FE.upd",
                PenLang::Dutch => "Update7DE.upd",
                PenLang::Italian => "Update7IE.upd",
                PenLang::Russia => "Update7RE.upd",
                _ => "Update7GE.upd",
            },
            PenRev::Wlan => "OTAUpdate.bin",
            PenRev::Unknown => "update.upd",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenLang {
    German,
    French,
    Dutch,
    Italian,
    Russia,
    English,
    Unknown,
}

impl PenLang {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "GERMAN" | "DE" => PenLang::German,
            "FRENCH" | "FR" => PenLang::French,
            "DUTCH" | "NL" => PenLang::Dutch,
            "ITALIAN" | "IT" => PenLang::Italian,
            "RUSSIA" | "RUSSIAN" | "RU" => PenLang::Russia,
            "ENGLISH" | "EN" => PenLang::English,
            _ => PenLang::Unknown,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PenLog {
    pub serial: String,
    pub firmware: String,
    pub language: String,
    pub build: String,
    #[serde(default)]
    pub rev: PenRev,
}

impl PenLog {
    pub fn fw_number(&self) -> Option<u32> {
        parse_fw_number(&self.firmware)
    }
}

pub fn parse_fw_number(fw: &str) -> Option<u32> {
    let clean = fw.trim().replace("MT", "");
    clean.get(clean.len().checked_sub(3)?..)?.parse().ok()
}

/// Parses `.tiptoi.log`: binary `0x00`/`0xFF`-delimited tokens (serial, fw, lang, mcu) or `KEY=VALUE` fallback.
pub fn parse_log(data: &[u8]) -> PenLog {
    if data.contains(&0x00) || data.contains(&0xFF) {
        let mut tokens: Vec<String> = Vec::new();
        let mut cur = Vec::new();
        for &b in data {
            if (0x01..=0xFE).contains(&b) {
                cur.push(b);
            } else if !cur.is_empty() {
                tokens.push(String::from_utf8_lossy(&cur).trim().to_string());
                cur.clear();
            }
        }
        if !cur.is_empty() {
            tokens.push(String::from_utf8_lossy(&cur).trim().to_string());
        }
        if !tokens.is_empty() {
            let serial = tokens.first().cloned().unwrap_or_default();
            let firmware = tokens.get(1).cloned().unwrap_or_default();
            let language = tokens.get(2).cloned().unwrap_or_default();
            let build = tokens.get(3).cloned().unwrap_or_else(|| "3201".to_string());
            let rev = PenRev::detect(&serial, &firmware, &build);
            return PenLog {
                serial,
                firmware,
                language,
                build,
                rev,
            };
        }
    }
    let text = String::from_utf8_lossy(data);
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let serial = kv.remove("serial").or_else(|| kv.remove("serialnumber")).unwrap_or_default();
    let firmware = kv.remove("firmware").or_else(|| kv.remove("firmwareversion")).unwrap_or_default();
    let language = kv.remove("language").unwrap_or_default();
    let build = kv
        .remove("build")
        .or_else(|| kv.remove("mcu"))
        .unwrap_or_else(|| if serial.is_empty() && firmware.is_empty() { String::new() } else { "3201".into() });
    let rev = PenRev::detect(&serial, &firmware, &build);
    PenLog {
        serial,
        firmware,
        language,
        build,
        rev,
    }
}

// ---------------------------------------------------------------- .gme headers

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmeHeader {
    pub id: u32,
    pub date: Option<String>,
    pub language: Option<String>,
}

fn is_plausible_date(s: &str) -> bool {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let y: u32 = s[0..4].parse().unwrap_or(0);
    let m: u32 = s[4..6].parse().unwrap_or(0);
    let d: u32 = s[6..8].parse().unwrap_or(0);
    (2000..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)
}

/// Parses a `.gme` header (`0x14..0x18` u32 ID, `CHOMPTECH` at `0x20`, `YYYYMMDD` at `0x52..0x5A` or `0x51..0x59`).
pub fn parse_gme_header(head: &[u8]) -> Option<GmeHeader> {
    if head.len() < 0x40 {
        return None;
    }
    let id = u32::from_le_bytes(head[0x14..0x18].try_into().ok()?);
    let text: String = head[0x20..]
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    if !text.contains("CHOMPTECH") {
        return None;
    }
    let date_at = |start: usize| -> Option<(String, Option<String>)> {
        let s = head.get(start..start + 8)?;
        let candidate = std::str::from_utf8(s).ok()?;
        if !is_plausible_date(candidate) {
            return None;
        }
        let tail: String = head[start + 8..]
            .iter()
            .take_while(|&&b| b.is_ascii_uppercase())
            .map(|&b| b as char)
            .collect();
        let lang = (!tail.is_empty()).then_some(tail);
        Some((candidate.to_string(), lang))
    };
    if let Some((date, language)) = date_at(0x52).or_else(|| date_at(0x51)) {
        return Some(GmeHeader {
            id,
            date: Some(date),
            language,
        });
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"Ver\d+\.\d+\.\d{2}\d{2}(\d{8})([A-Z]*)").unwrap());
    let caps = re.captures(&text);
    let date = caps
        .as_ref()
        .map(|c| c[1].to_string())
        .filter(|d| is_plausible_date(d));
    let language = caps
        .as_ref()
        .map(|c| c[2].to_string())
        .filter(|l| !l.is_empty());
    Some(GmeHeader { id, date, language })
}

/// Why a title file cannot be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Damage {
    Unreadable(String),
    NoHeader,
    /// Cut off or changed: the byte sum in the last four bytes does not match.
    Checksum,
}

impl Damage {
    pub fn describe(&self) -> String {
        match self {
            Damage::Unreadable(e) => crate::lang::tf!("cannot be read ({e})", "nicht lesbar ({e})"),
            Damage::NoHeader => crate::lang::t("not a tiptoi title file", "keine tiptoi-Titeldatei").into(),
            Damage::Checksum => crate::lang::t("incomplete or damaged", "unvollständig oder beschädigt").into(),
        }
    }
}

/// A `.gme` ends with a little-endian u32: the sum of all bytes before it. `on_read` gets the
/// bytes read so far, and stops the check when it returns false.
pub fn check_gme(path: &Path, mut on_read: impl FnMut(u64) -> bool) -> Option<Damage> {
    let unreadable = |e: std::io::Error| Some(Damage::Unreadable(e.to_string()));
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return unreadable(e),
    };
    let mut buf = vec![0u8; 1 << 20];
    let (mut sum, mut tail, mut first) = (0u32, [0u8; 4], true);
    let mut read = 0u64;
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return unreadable(e),
        };
        if first {
            first = false;
            if parse_gme_header(&buf[..n]).is_none() {
                return Some(Damage::NoHeader);
            }
        }
        for &b in &buf[..n] {
            // The last four bytes seen so far are the stored sum, not part of it.
            sum = sum.wrapping_add(tail[0] as u32);
            tail = [tail[1], tail[2], tail[3], b];
        }
        read += n as u64;
        if !on_read(n as u64) {
            return None;
        }
    }
    if first {
        return Some(Damage::NoHeader);
    }
    // `tail` started as zeros, so `sum` covers exactly the bytes before the last four.
    (u32::from_le_bytes(tail) != sum || read < 0x44).then_some(Damage::Checksum)
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub file: String,
    pub size: u64,
    pub header: Option<GmeHeader>,
}

impl Installed {
    pub fn stem(&self) -> &str {
        self.file
            .strip_suffix(".gme")
            .or_else(|| self.file.strip_suffix(".GME"))
            .unwrap_or(&self.file)
    }

    pub fn id(&self) -> Option<u32> {
        self.header.as_ref().map(|h| h.id)
    }

    pub fn date(&self) -> Option<&str> {
        self.header.as_ref()?.date.as_deref()
    }

    pub fn outdated(&self, cat: &Catalog) -> bool {
        let (Some(p), Some(d)) = (cat.match_installed(self), self.date()) else {
            return false;
        };
        p.version.as_str() > d
    }
}

// ---------------------------------------------------------------- firmware status

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirmwareStatus {
    UpToDate {
        pen_fw: String,
    },
    UpdateAvailable {
        pen_fw: String,
        new_fw: String,
        target_file: String,
    },
    DifferentGeneration {
        pen_fw: String,
        catalog_fw: String,
        pen_rev: PenRev,
    },
    Unknown,
}

// ---------------------------------------------------------------- pen

/// Reads any `LanguageInfo*.txt` file on the pen to resolve the exact update filename for its
/// language, falling back to the built-in `PenRev` table.
fn find_fw_target(root: &Path, log: &PenLog) -> String {
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with("languageinfo")
                && name.ends_with(".txt")
                && let Ok(text) = fs::read_to_string(e.path())
                && let Some(found) = parse_language_info_file(&text, &log.language)
            {
                return found;
            }
        }
    }
    log.rev.firmware_target_file(&log.language).to_string()
}

#[derive(Debug, Clone)]
pub struct TiptoiPen {
    pub root: PathBuf,
    pub log: PenLog,
    /// Read when the pen was opened, so the UI never touches the pen while drawing.
    pub fw_target: String,
    pub space_at_open: Option<(u64, u64)>,
}

impl TiptoiPen {
    pub fn open(root: PathBuf) -> Result<TiptoiPen> {
        if is_inside_protected(&root) {
            bail!("refusing to open protected tiptoi folder {}", root.display());
        }
        if !is_tiptoi_root(&root) {
            bail!("{} is not a tiptoi pen (no .tiptoi.log, no label 'tiptoi')", root.display());
        }
        let log_path = crate::pen::find_ci(&root, ".tiptoi.log");
        let log = fs::read(&log_path)
            .map(|d| parse_log(&d))
            .unwrap_or_default();
        let fw_target = find_fw_target(&root, &log);
        let space_at_open = crate::pen::fs_space(&root);
        Ok(TiptoiPen { root, log, fw_target, space_at_open })
    }

    pub fn detect_all() -> Vec<TiptoiPen> {
        crate::pen::Pen::ensure_automount();
        let mut roots: Vec<PathBuf> = Vec::new();
        let fake = crate::pen::fake_mounts();
        let real = fake.is_none();
        roots.extend(fake.unwrap_or_default());
        #[cfg(target_os = "linux")]
        for m in fs::read_to_string("/proc/self/mounts").unwrap_or_default().lines() {
            let mut it = m.split(' ');
            let (Some(node), Some(mp), Some(fs_ty)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            if real && node.starts_with("/dev/") && matches!(fs_ty, "vfat" | "msdos" | "exfat" | "fuseblk") {
                roots.push(PathBuf::from(crate::pen::unescape_mount(mp)));
            }
        }
        #[cfg(target_os = "macos")]
        if real && let Ok(rd) = fs::read_dir("/Volumes") {
            roots.extend(rd.flatten().map(|e| e.path()));
        }
        #[cfg(windows)]
        if real {
            roots.extend((b'D'..=b'Z').map(|l| PathBuf::from(format!("{}:\\", l as char))));
        }

        let mut pens: Vec<TiptoiPen> = Vec::new();
        for r in roots {
            if is_tiptoi_root(&r)
                && !pens.iter().any(|p| p.root == r)
                && let Ok(p) = TiptoiPen::open(r)
            {
                pens.push(p);
            }
        }
        pens
    }

    pub fn select(want: Option<&str>) -> Result<TiptoiPen> {
        if let Some(w) = want
            && Path::new(w).is_dir()
        {
            return TiptoiPen::open(PathBuf::from(w));
        }
        let mut all = Self::detect_all();
        match (want, all.len()) {
            (_, 0) => bail!("no tiptoi pen found; is it plugged in? (or pass --pen <mountpoint>)"),
            (Some(w), _) => all
                .into_iter()
                .find(|p| p.log.serial == w || p.root == Path::new(w))
                .ok_or_else(|| anyhow::anyhow!("no connected tiptoi pen matches '{w}'")),
            (None, 1) => Ok(all.remove(0)),
            (None, _) => bail!(
                "several tiptoi pens connected, pick one with --pen: {}",
                all.iter()
                    .map(|p| format!("{} ({})", p.log.serial, p.root.display()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    pub fn key(&self) -> String {
        if self.log.serial.is_empty() {
            self.root.display().to_string()
        } else {
            self.log.serial.clone()
        }
    }

    pub fn display_name(&self) -> String {
        match (self.log.serial.as_str(), self.log.language.as_str()) {
            ("", _) => format!("tiptoi ({})", self.root.display()),
            (s, "") => format!("tiptoi {s}"),
            (s, l) => {
                let lang = match (crate::lang::de(), l.to_uppercase().as_str()) {
                    (true, "GERMAN") => "deutsch".to_string(),
                    (true, "ENGLISH") => "englisch".to_string(),
                    (true, "FRENCH") => "französisch".to_string(),
                    (true, "ITALIAN") => "italienisch".to_string(),
                    (true, "DUTCH") => "niederländisch".to_string(),
                    _ => l.to_lowercase(),
                };
                format!("tiptoi {s} ({lang})")
            }
        }
    }

    pub fn installed(&self) -> Vec<Installed> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(&self.root) else {
            return out;
        };
        for e in rd.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            if !file.to_lowercase().ends_with(".gme") || file.starts_with('.') {
                continue;
            }
            let stem = &file[..file.len() - 4];
            if is_protected_stem(stem) {
                continue;
            }
            let path = e.path();
            if !path.is_file() {
                continue;
            }
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            let mut head = [0u8; 0x100];
            let n = fs::File::open(&path)
                .and_then(|mut f| f.read(&mut head))
                .unwrap_or(0);
            out.push(Installed {
                file,
                size,
                header: parse_gme_header(&head[..n]),
            });
        }
        out.sort_by_key(|i| i.file.to_lowercase());
        out
    }

    pub fn space(&self) -> Option<(u64, u64)> {
        crate::pen::fs_space(&self.root)
    }

    /// Ensures a mountpoint that came from a real device mount is still mounted before writing.
    fn require_live(&self) -> Result<()> {
        if !self.root.is_dir() {
            bail!("tiptoi pen at {} is no longer present", self.root.display());
        }
        #[cfg(target_os = "linux")]
        {
            let mp = self.root.to_string_lossy();
            let on_media = mp.starts_with("/run/media/") || mp.starts_with("/media/") || mp.starts_with("/mnt/");
            if on_media {
                let mounted = fs::read_to_string("/proc/self/mounts")
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| l.split(' ').nth(1))
                    .any(|m| crate::pen::unescape_mount(m) == mp.as_ref());
                if !mounted {
                    bail!("tiptoi pen mountpoint {} is no longer mounted", self.root.display());
                }
            }
        }
        Ok(())
    }

    pub fn delete(&self, file: &str) -> Result<()> {
        if !is_safe_name(file) || !file.to_lowercase().ends_with(".gme") {
            bail!("refusing to delete '{file}'");
        }
        let stem = &file[..file.len() - 4];
        if is_protected_stem(stem) {
            bail!("refusing to delete protected title '{file}'");
        }
        self.require_live()?;
        let _lock = crate::pen::write_lock(&self.root);
        let _guard = crate::pen::Pen::write_guard(&self.root)
            .map_err(|e| anyhow::anyhow!("making pen writable: {e}"))?;
        let target = crate::pen::find_ci(&self.root, file);
        fs::remove_file(&target).with_context(|| format!("deleting {file}"))?;
        sync_dir(&self.root);
        Ok(())
    }

    /// Writes a downloaded title under its catalog name, then removes older copies of the same
    /// title kept under another file name (matched by URL name or unique id).
    pub fn install_title(&self, cached: &Path, p: &Product, cat: &Catalog, sink: &dyn ProgressSink, task_id: TaskId) -> Result<()> {
        let name = p.file_name();
        self.put_verified(cached, &name, sink, task_id, None)?;
        for old in self.installed() {
            if !old.file.eq_ignore_ascii_case(&name) && cat.match_installed(&old).is_some_and(|m| m.name == p.name) {
                self.delete(&old.file)?;
            }
        }
        Ok(())
    }

    /// Reads every title on the pen and returns the damaged ones, with progress over all bytes.
    pub fn check_titles(&self, sink: &dyn ProgressSink, task_id: TaskId) -> Result<Vec<(String, Damage)>> {
        let titles = self.installed();
        sink.set_phase(task_id, Phase::Verifying);
        sink.set_len(task_id, titles.iter().map(|t| t.size).sum());
        let mut out = Vec::new();
        for t in titles {
            let damage = check_gme(&self.root.join(&t.file), |n| {
                sink.inc(task_id, n);
                !sink.is_cancelled()
            });
            if sink.is_cancelled() {
                bail!("cancelled");
            }
            if let Some(d) = damage {
                out.push((t.file, d));
            }
        }
        Ok(out)
    }

    /// Copies `src` to the pen as `file`: cluster-aware space check, `.part` write, flash `sync_all`,
    /// SHA-256 read-back verification off the pen, and atomic rename.
    pub fn put_verified(
        &self,
        src: &Path,
        file: &str,
        sink: &dyn ProgressSink,
        task_id: TaskId,
        cancel_key: Option<&str>,
    ) -> Result<()> {
        if !is_safe_name(file) {
            bail!("unsafe file name '{file}'");
        }
        let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
        if is_protected_stem(stem) {
            bail!("refusing to overwrite protected name '{file}'");
        }
        self.require_live()?;
        let total = fs::metadata(src)?.len();
        let src_sha = checksum::sha256_file(src)?;

        // Under the lock, so writes of other jobs are already counted.
        let _lock = crate::pen::write_lock(&self.root);
        if let Some((_, free)) = self.space() {
            // Cluster-round peak usage: old file remains until rename finishes.
            let needed = round_to_cluster(&self.root, total);
            if needed > free {
                bail!(
                    "not enough free space on pen: need {}, free {}",
                    crate::pen::human(needed),
                    crate::pen::human(free)
                );
            }
        }
        let _guard = crate::pen::Pen::write_guard(&self.root)
            .map_err(|e| anyhow::anyhow!("making pen writable: {e}"))?;
        let part = self.root.join(format!("{file}.part"));
        let dest = self.root.join(file);

        sink.set_phase(task_id, Phase::WritingToPen);
        sink.set_len(task_id, total);
        sink.set_pos(task_id, 0);

        let result = (|| -> Result<()> {
            let mut r = fs::File::open(src)?;
            let mut w = fs::File::create(&part)?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                if sink.is_job_cancelled(cancel_key) {
                    bail!("cancelled");
                }
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n])?;
                sink.inc(task_id, n as u64);
            }
            sink.set_phase(task_id, Phase::FlushingFlash);
            w.sync_all()?;
            drop(w);

            sink.set_phase(task_id, Phase::Verifying);
            let actual_len = fs::metadata(&part)?.len();
            if actual_len != total {
                bail!("size mismatch after writing {file}: expected {total}, got {actual_len}");
            }
            let pen_sha = checksum::sha256_file(&part)?;
            if pen_sha != src_sha {
                bail!("SHA-256 verification failed on pen for {file}");
            }
            fs::rename(&part, &dest)?;
            sync_dir(&self.root);
            Ok(())
        })();

        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result.with_context(|| format!("writing {file} to the pen"))
    }

    pub fn import_local_gme(
        &self,
        src: &Path,
        sink: &dyn ProgressSink,
        task_id: TaskId,
    ) -> Result<String> {
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid local file path")?
            .to_string();
        if !name.to_lowercase().ends_with(".gme") {
            bail!("not a .gme file: {name}");
        }
        let stem = &name[..name.len() - 4];
        if !is_safe_name(&name) || is_protected_stem(stem) {
            bail!("refusing unsafe or protected filename '{name}'");
        }
        let mut head = [0u8; 0x100];
        let n = fs::File::open(src)?.read(&mut head)?;
        if parse_gme_header(&head[..n]).is_none() {
            bail!("{name} does not have a valid CHOMPTECH .gme header");
        }
        if let Some(d) = check_gme(src, |_| true) {
            bail!("{name} is {}", d.describe());
        }
        self.put_verified(src, &name, sink, task_id, None)?;
        Ok(name)
    }

    /// Scans for OS index/trash clutter and leftover `.part` files (without following symlinks).
    pub fn junk_files(&self) -> Vec<(PathBuf, u64)> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(&self.root) else {
            return out;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            let Ok(md) = fs::symlink_metadata(&path) else {
                continue;
            };
            if md.file_type().is_symlink() {
                continue;
            }
            let is_junk_dir = md.is_dir()
                && (name == ".Spotlight-V100"
                    || name == ".fseventsd"
                    || name == ".Trashes"
                    || name == ".Trash"
                    || name.starts_with(".Trash-"));
            let is_junk_file = md.is_file()
                && (name.starts_with("._")
                    || name == ".DS_Store"
                    || name.eq_ignore_ascii_case("Thumbs.db")
                    || name.ends_with(".part"));
            if is_junk_dir {
                out.push((path.clone(), dir_size_no_follow(&path)));
            } else if is_junk_file {
                out.push((path, md.len()));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub fn clean_junk(&self) -> Result<(usize, u64)> {
        let junk = self.junk_files();
        if junk.is_empty() {
            return Ok((0, 0));
        }
        self.require_live()?;
        let _lock = crate::pen::write_lock(&self.root);
        let _guard = crate::pen::Pen::write_guard(&self.root)
            .map_err(|e| anyhow::anyhow!("making pen writable: {e}"))?;
        let mut count = 0usize;
        let mut freed = 0u64;
        for (path, bytes) in junk {
            let res = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if res.is_ok() {
                count += 1;
                freed += bytes;
            }
        }
        sync_dir(&self.root);
        Ok((count, freed))
    }

    /// Update file name the pen looks for, as found when it was opened.
    pub fn firmware_target_file(&self) -> String {
        if self.fw_target.is_empty() {
            find_fw_target(&self.root, &self.log)
        } else {
            self.fw_target.clone()
        }
    }

    pub fn firmware_status(&self, cat_fw: Option<&Firmware>) -> FirmwareStatus {
        let Some(fw) = cat_fw else {
            return FirmwareStatus::Unknown;
        };
        if self.log.firmware.is_empty() {
            return FirmwareStatus::Unknown;
        }
        let fw_rev = fw.revision();
        // Second letter is the language (6GE027: G = German); never offer another language's image.
        let lang = |v: &str| v.chars().nth(1).filter(|c| c.is_ascii_alphabetic());
        let other_lang = matches!((lang(&self.log.firmware), lang(&fw.version)), (Some(a), Some(b)) if a != b);
        if self.log.rev != fw_rev || fw_rev == PenRev::Unknown || other_lang {
            return FirmwareStatus::DifferentGeneration {
                pen_fw: self.log.firmware.clone(),
                catalog_fw: fw.version.clone(),
                pen_rev: self.log.rev,
            };
        }
        match (self.log.fw_number(), fw.build_number()) {
            (Some(cur), Some(new)) if new > cur => FirmwareStatus::UpdateAvailable {
                pen_fw: self.log.firmware.clone(),
                new_fw: fw.version.clone(),
                target_file: self.firmware_target_file(),
            },
            (Some(_), Some(_)) => FirmwareStatus::UpToDate {
                pen_fw: self.log.firmware.clone(),
            },
            _ => FirmwareStatus::Unknown,
        }
    }

    /// Downloads, verifies 32-bit byte-sum checksum, and stages a firmware `.upd` only if compatible.
    pub async fn stage_firmware(
        &self,
        client: &reqwest::Client,
        fw: &Firmware,
        sink: &dyn ProgressSink,
        task_id: TaskId,
    ) -> Result<String> {
        let target_file = match self.firmware_status(Some(fw)) {
            FirmwareStatus::UpdateAvailable { target_file, .. } => target_file,
            FirmwareStatus::UpToDate { pen_fw } => bail!("firmware {pen_fw} is already up to date"),
            FirmwareStatus::DifferentGeneration { pen_fw, catalog_fw, pen_rev } => bail!(
                "refusing firmware {catalog_fw}: incompatible with {} ({pen_fw})",
                pen_rev.label()
            ),
            FirmwareStatus::Unknown => bail!("cannot verify firmware compatibility for this pen"),
        };
        if !catalog_url_allowed(&fw.url) {
            bail!("refusing non-https firmware URL {}", fw.url);
        }
        if !is_safe_name(&fw.version) {
            bail!("unsafe firmware version '{}'", fw.version);
        }
        let fw_dir = cache_dir().join("firmware");
        fs::create_dir_all(&fw_dir)?;
        let cached = fw_dir.join(format!("{}.upd", fw.version));
        let valid_cached = cached.is_file()
            && fs::metadata(&cached).map(|m| m.len() > 0 && m.len() <= MAX_FIRMWARE_BYTES).unwrap_or(false)
            && fs::read(&cached).map(|b| firmware_byte_sum(&b) == (fw.checksum as u32)).unwrap_or(false);
        if !valid_cached {
            sink.set_phase(task_id, Phase::Downloading { segments: 1 });
            let r = client
                .get(&fw.url)
                .timeout(std::time::Duration::from_secs(60))
                .send()
                .await?;
            if !r.status().is_success() {
                bail!("firmware download failed: HTTP {}", r.status());
            }
            let bytes = r.bytes().await?;
            if bytes.is_empty() || bytes.len() as u64 > MAX_FIRMWARE_BYTES {
                bail!("firmware {} has unexpected size ({} bytes)", fw.version, bytes.len());
            }
            let sum = firmware_byte_sum(&bytes);
            if sum != fw.checksum as u32 {
                bail!(
                    "firmware checksum mismatch for {}: expected {}, got {sum}",
                    fw.version,
                    fw.checksum
                );
            }
            let part = cached.with_extension("upd.part");
            fs::write(&part, &bytes)?;
            fs::rename(&part, &cached)?;
        }
        self.put_verified(&cached, &target_file, sink, task_id, None)?;
        Ok(target_file)
    }

    pub fn eject(&self) -> Result<()> {
        crate::pen::Pen::eject(&self.root)
    }
}

fn parse_language_info_file(text: &str, pen_lang: &str) -> Option<String> {
    let want = pen_lang.trim().to_uppercase();
    let mut german_fallback = None;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 && parts[2].to_lowercase().ends_with(".upd") {
            if parts[1].eq_ignore_ascii_case(&want) {
                return Some(parts[2].to_string());
            }
            if parts[1].eq_ignore_ascii_case("GERMAN") {
                german_fallback = Some(parts[2].to_string());
            }
        }
    }
    if want.is_empty() { german_fallback } else { None }
}

pub fn firmware_byte_sum(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |acc, &b| acc.wrapping_add(b as u32))
}

fn dir_size_no_follow(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(md) = fs::symlink_metadata(&p) else {
            continue;
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            total += dir_size_no_follow(&p);
        } else if md.is_file() {
            total += md.len();
        }
    }
    total
}

fn round_to_cluster(mount: &Path, bytes: u64) -> u64 {
    #[cfg(unix)]
    if let Ok(st) = nix::sys::statvfs::statvfs(mount) {
        let b = st.fragment_size();
        if b > 0 {
            return bytes.div_ceil(b) * b;
        }
    }
    let _ = mount;
    bytes
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

pub fn is_tiptoi_root(root: &Path) -> bool {
    if is_inside_protected(root) {
        return false;
    }
    if crate::pen::find_ci(root, "configure").join("settings.ini").is_file() {
        return false;
    }
    if crate::pen::find_ci(root, ".tiptoi.log").is_file() {
        return true;
    }
    root.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .is_some_and(|n| n.starts_with("tiptoi"))
        && root.is_dir()
}

// ---------------------------------------------------------------- download

pub fn cache_dir() -> PathBuf {
    let d = crate::paths::cache_dir().join("tiptoi");
    let _ = fs::create_dir_all(&d);
    d
}

/// Downloads a `.gme` into the cache using 1 gentle resumable HTTPS stream, verifies size + header + SHA-256.
pub async fn download_with_progress(
    client: &reqwest::Client,
    p: &Product,
    sink: &dyn ProgressSink,
    task_id: TaskId,
    cancel_key: Option<&str>,
) -> Result<PathBuf> {
    if !is_safe_name(&p.version) || !is_safe_name(&p.name) || is_protected_stem(&p.name) {
        bail!("unsafe catalog entry '{}'", p.name);
    }
    if !catalog_url_allowed(&p.url) {
        bail!("refusing non-https product URL {}", p.url);
    }
    let dir = cache_dir().join(&p.version);
    fs::create_dir_all(&dir)?;
    let target = dir.join(p.file_name());
    if target.is_file() {
        let len = fs::metadata(&target)?.len();
        if checksum::verify_cached(&target, len, None)?.is_some() {
            sink.set_len(task_id, len);
            sink.set_pos(task_id, len);
            return Ok(target);
        }
    }

    let part = dir.join(format!("{}.part", p.file_name()));
    let url = encode_url(&p.url);
    sink.set_phase(task_id, Phase::Downloading { segments: 1 });

    let mut offset = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(&url);
    if offset > 0 {
        req = req.header("Range", format!("bytes={offset}-"));
    }
    let resp = req.send().await?;
    let status = resp.status();
    let resp = if status.as_u16() == 416 && offset > 0 {
        let _ = fs::remove_file(&part);
        offset = 0;
        client.get(&url).send().await?
    } else {
        resp
    };
    let status = resp.status();
    if !status.is_success() {
        bail!("{}: HTTP {status}", p.url);
    }
    let mut file = if status.as_u16() == 206 {
        fs::OpenOptions::new().append(true).open(&part)?
    } else {
        offset = 0;
        fs::File::create(&part)?
    };
    let total = resp.content_length().map(|l| l + offset).unwrap_or(0);
    sink.set_len(task_id, total);
    sink.set_pos(task_id, offset);
    let mut done = offset;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if sink.is_job_cancelled(cancel_key) {
            bail!("cancelled");
        }
        let c = chunk?;
        file.write_all(&c)?;
        done += c.len() as u64;
        sink.set_len(task_id, total.max(done));
        sink.set_pos(task_id, done);
    }
    file.sync_all()?;
    drop(file);

    if total != 0 && done != total {
        bail!("download of {} incomplete ({done} of {total} bytes)", p.name);
    }
    let mut head = [0u8; 0x100];
    let n = fs::File::open(&part)?.read(&mut head)?;
    if parse_gme_header(&head[..n]).is_none() {
        let _ = fs::remove_file(&part);
        bail!("downloaded file for {} is not a valid CHOMPTECH .gme", p.name);
    }
    if check_gme(&part, |_| true).is_some() {
        let _ = fs::remove_file(&part);
        bail!("download of {} is damaged (checksum); try again", p.name);
    }
    checksum::verify_and_record(&part, done, None)?;
    let sha = checksum::sha256_file(&part)?;
    fs::rename(&part, &target)?;
    let _ = checksum::write_sidecar(&target, &sha, done);
    Ok(target)
}

/// Installs titles as a pipeline: up to `parallel` downloads at once while one verified write at a
/// time puts the finished ones on the pen. Titles sent on `more` join the run. Keys are file names.
pub async fn install_many(
    client: &reqwest::Client,
    pen: &TiptoiPen,
    cat: &Catalog,
    first: Vec<Product>,
    more: Option<tokio::sync::mpsc::UnboundedReceiver<Product>>,
    parallel: usize,
    sink: std::sync::Arc<dyn ProgressSink>,
) -> crate::pipeline::Outcome {
    use crate::lang::tf;
    let fetch = {
        let (client, sink) = (client.clone(), sink.clone());
        move |p: Product| {
            let (client, sink) = (client.clone(), sink.clone());
            async move {
                let t = sink.start(
                    tf!("Downloading {}", "Lade {}", p.name.replace('_', " ")),
                    0,
                    Phase::Connecting,
                    crate::progress::url_host(&p.url),
                );
                let open = crate::progress::Unfinished::new(&sink, t);
                let r = download_with_progress(&client, &p, sink.as_ref(), t, None).await;
                open.done();
                sink.finish(t, r.is_ok(), r.as_ref().map(|_| "downloaded".to_string()).unwrap_or_else(|e| format!("{e:#}")));
                r.map(|path| (p, path))
            }
        }
    };
    let write = {
        let (pen, cat, sink) = (pen.clone(), cat.clone(), sink.clone());
        move |(p, path): (Product, PathBuf)| {
            if sink.is_cancelled() {
                bail!("cancelled");
            }
            let t = sink.start(
                tf!("Writing {} to the pen", "Schreibe {} auf den Stift", p.name.replace('_', " ")),
                0,
                Phase::WritingToPen,
                None,
            );
            let r = pen.install_title(&path, &p, &cat, sink.as_ref(), t);
            sink.finish(t, r.is_ok(), r.as_ref().map(|_| "written".to_string()).unwrap_or_else(|e| format!("{e:#}")));
            r
        }
    };
    let s = sink.clone();
    crate::pipeline::run(first, more, parallel, |p| p.file_name(), move || s.is_cancelled(), fetch, write).await
}

// ---------------------------------------------------------------- known-pens registry

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PenKind {
    Bookii,
    Tiptoi,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownPen {
    pub kind: PenKind,
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub firmware: String,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub rev: PenRev,
    pub last_seen: String,
    #[serde(default)]
    pub last_backup: Option<String>,
}

fn known_pens_path() -> PathBuf {
    crate::paths::config_dir().join("known-pens.json")
}

pub fn load_known_pens() -> Vec<KnownPen> {
    let Ok(bytes) = fs::read(known_pens_path()) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn record_known_pen(entry: KnownPen) {
    let path = known_pens_path();
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let mut list = load_known_pens();
    if let Some(existing) = list.iter_mut().find(|x| x.kind == entry.kind && x.id == entry.id) {
        let prev_bk = existing.last_backup.clone();
        *existing = entry;
        if existing.last_backup.is_none() {
            existing.last_backup = prev_bk;
        }
    } else {
        list.push(entry);
    }
    if let Ok(json) = serde_json::to_vec_pretty(&list) {
        let _ = fs::write(&path, json);
    }
}

pub fn record_tiptoi_seen(pen: &TiptoiPen, backup_time: Option<String>) {
    record_known_pen(KnownPen {
        kind: PenKind::Tiptoi,
        id: pen.key(),
        label: pen.display_name(),
        firmware: pen.log.firmware.clone(),
        build: pen.log.build.clone(),
        language: pen.log.language.clone(),
        rev: pen.log.rev,
        last_seen: chrono::Local::now().to_rfc3339(),
        last_backup: backup_time,
    });
}

// ---------------------------------------------------------------- backup & restore

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupFile {
    pub rel: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub serial: String,
    pub firmware: String,
    pub language: String,
    pub build: String,
    #[serde(default)]
    pub rev: PenRev,
    pub created: String,
    pub files: usize,
    pub bytes: u64,
    #[serde(default)]
    pub entries: Vec<BackupFile>,
}

#[derive(Debug, Clone)]
pub struct BackupSummary {
    pub serial: String,
    pub dir: PathBuf,
    pub folder_name: String,
    pub manifest: Option<BackupManifest>,
}

pub fn default_backup_root() -> PathBuf {
    dirs::document_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Otter tiptoi Backups")
}

/// Backs up the pen to `<root>/<serial>/<YYYYMMDD-HHMMSS>/`, deduplicating unchanged files via hard links
/// against the most recent prior backup of the same serial.
pub fn backup_with_progress(
    pen: &TiptoiPen,
    root: &Path,
    sink: &dyn ProgressSink,
    task_id: TaskId,
) -> Result<PathBuf> {
    let serial = backup_folder(&pen.log.serial);
    let prev = list_backups(root, &serial).into_iter().next();
    let prev_manifest: Option<BackupManifest> = prev
        .as_ref()
        .and_then(|d| fs::read(d.join("otter-backup.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok());

    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let done = root.join(&serial).join(&stamp);
    // Written under a .partial name and renamed once complete, so a cut-off copy is never listed.
    let dest = root.join(&serial).join(format!("{stamp}{PARTIAL}"));
    fs::create_dir_all(&dest)?;

    let mut files = Vec::new();
    collect(&pen.root, &pen.root, &mut files)?;
    let total: u64 = files.iter().map(|(_, s)| *s).sum();
    sink.set_phase(task_id, Phase::ReadingPen);
    sink.set_len(task_id, total);
    sink.set_pos(task_id, 0);
    // A cancelled or failed backup leaves nothing behind.
    let res = copy_snapshot(pen, &files, &dest, prev.as_ref().zip(prev_manifest.as_ref()), sink, task_id);
    let manifest_entries = match res {
        Ok(m) => m,
        Err(e) => {
            let _ = fs::remove_dir_all(&dest);
            return Err(e);
        }
    };
    let created = chrono::Local::now().to_rfc3339();
    let manifest = BackupManifest {
        serial: pen.log.serial.clone(),
        firmware: pen.log.firmware.clone(),
        language: pen.log.language.clone(),
        build: pen.log.build.clone(),
        rev: pen.log.rev,
        created: created.clone(),
        files: files.len(),
        bytes: total,
        entries: manifest_entries,
    };
    fs::write(dest.join("otter-backup.json"), serde_json::to_vec_pretty(&manifest)?)?;
    fs::rename(&dest, &done)?;
    record_tiptoi_seen(pen, Some(created));
    Ok(done)
}

/// Copies the pen's files into `dest` (hard links for files unchanged since `prev`), cancellable
/// between 1 MiB chunks. Returns the manifest entries.
fn copy_snapshot(
    pen: &TiptoiPen,
    files: &[(PathBuf, u64)],
    dest: &Path,
    prev: Option<(&PathBuf, &BackupManifest)>,
    sink: &dyn ProgressSink,
    task_id: TaskId,
) -> Result<Vec<BackupFile>> {
    let mut entries = Vec::with_capacity(files.len());
    for (rel, size) in files {
        if sink.is_cancelled() {
            bail!("cancelled");
        }
        let src = pen.root.join(rel);
        let to = dest.join(rel);
        if let Some(d) = to.parent() {
            fs::create_dir_all(d)?;
        }
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        // One pass over the pen: hash while copying; an unchanged file then becomes a hard link.
        let sha = {
            use sha2::Digest;
            let mut r = fs::File::open(&src).with_context(|| format!("reading {}", rel.display()))?;
            let mut w = fs::File::create(&to)?;
            let mut hasher = sha2::Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            loop {
                if sink.is_cancelled() {
                    bail!("cancelled");
                }
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                w.write_all(&buf[..n])?;
                sink.inc(task_id, n as u64);
            }
            w.sync_all()?;
            hasher.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        if let Some((pdir, pm)) = prev
            && pm.entries.iter().any(|e| e.rel == rel_str && e.size == *size && e.sha256 == sha)
            && pdir.join(rel).is_file()
        {
            let tmp = to.with_extension("otter-link");
            if fs::hard_link(pdir.join(rel), &tmp).is_ok() {
                fs::rename(&tmp, &to)?;
            }
        }
        entries.push(BackupFile { rel: rel_str, size: *size, sha256: sha });
    }
    Ok(entries)
}

const PARTIAL: &str = ".partial";

fn collect(base: &Path, dir: &Path, out: &mut Vec<(PathBuf, u64)>) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if SKIP_IN_BACKUP.contains(&name.as_str()) || name.starts_with(".Trash") || name.ends_with(".part") {
            continue;
        }
        let path = e.path();
        let md = fs::symlink_metadata(&path)?;
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            collect(base, &path, out)?;
        } else if md.is_file()
            && let Ok(rel) = path.strip_prefix(base)
        {
            out.push((rel.to_path_buf(), md.len()));
        }
    }
    Ok(())
}

/// Folder name for a pen's backups: its serial, with anything but letters, digits, - and _ replaced.
fn backup_folder(serial: &str) -> String {
    let s: String = serial
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if s.is_empty() { "pen".into() } else { s }
}

pub fn list_backups(root: &Path, serial: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(root.join(serial))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !p.to_string_lossy().ends_with(PARTIAL))
        .collect();
    v.sort();
    v.reverse();
    v
}

pub fn list_all_backups(root: &Path) -> Vec<BackupSummary> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let serial = e.file_name().to_string_lossy().into_owned();
        for dir in list_backups(root, &serial) {
            let folder_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let manifest = fs::read(dir.join("otter-backup.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            out.push(BackupSummary {
                serial: serial.clone(),
                dir,
                folder_name,
                manifest,
            });
        }
    }
    out.sort_by(|a, b| b.folder_name.cmp(&a.folder_name));
    out
}

pub fn restore_with_progress(
    pen: &TiptoiPen,
    backup_dir: &Path,
    replace: bool,
    sink: &dyn ProgressSink,
    task_id: TaskId,
) -> Result<Vec<String>> {
    let manifest: Option<BackupManifest> = fs::read(backup_dir.join("otter-backup.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let mut done = Vec::new();
    for e in fs::read_dir(backup_dir)?.flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        if !file.to_lowercase().ends_with(".gme") || !e.path().is_file() {
            continue;
        }
        let stem = &file[..file.len() - 4];
        if is_protected_stem(stem) {
            continue;
        }
        if !replace && pen.root.join(&file).exists() {
            continue;
        }
        if let Some(m) = &manifest
            && let Some(entry) = m.entries.iter().find(|x| x.rel == file)
        {
            let actual = checksum::sha256_file(&e.path())?;
            if actual != entry.sha256 {
                bail!("backup file {file} failed SHA-256 check against otter-backup.json");
            }
        } else {
            // No manifest to check against (older or hand-made backup): at least a valid header.
            let mut head = [0u8; 0x100];
            let n = fs::File::open(e.path())?.read(&mut head)?;
            if parse_gme_header(&head[..n]).is_none() || check_gme(&e.path(), |_| true).is_some() {
                bail!("backup file {file} is not a valid title");
            }
        }
        pen.put_verified(&e.path(), &file, sink, task_id, None)?;
        done.push(file);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::NullSink;

    const CSV: &str = "CSV file version,Firmware version,Firmware checksum,Firmware download address\r\n\
26092403,6GE027,1872396468,https://cdn.ravensburger.de/db/Firmware-Files/de/27/REV12/Update6E.upd\r\n\
Items._id,Items._version,Items._url,Items._fileName\r\n\
0,v201022.1,https://cdn.ravensburger.de/db/x/OTAUpdate.bin,\r\n\
57,20141105,https://cdn.ravensburger.de/db/applications/Weltkarte.gme,Weltkarte\r\n\
1,20111024,https://cdn.ravensburger.de/db/applications/WWW%20Bauernhof.gme,\r\n\
68,20190929,https://cdn.ravensburger.de/db/applications/QuizSport.gme,QuizSport\r\n\
68,20190929,https://cdn.ravensburger.de/db/applications/WissenQuizzenDinosaurier.gme,WissenQuizzenDinosaurier\r\n\
9,20200101,https://cdn.ravensburger.de/db/applications/evil.gme,../evil\r\n\
10,20200101,https://cdn.ravensburger.de/db/applications/system.gme,system\r\n";

    #[test]
    fn catalog_parses_and_disambiguates_duplicate_ids() {
        let c = parse_catalog(CSV);
        assert_eq!(c.products.len(), 4);
        assert_eq!(c.by_unique_id(1).unwrap().name, "WWW Bauernhof");
        assert!(c.by_unique_id(57).is_some());
        assert!(c.by_unique_id(68).is_none());

        // Duplicate ID 68 must match by filename stem, never cross-match.
        let dino = Installed {
            file: "WissenQuizzenDinosaurier.gme".into(),
            size: 10,
            header: Some(GmeHeader {
                id: 68,
                date: Some("20180101".into()),
                language: None,
            }),
        };
        assert_eq!(c.match_installed(&dino).unwrap().name, "WissenQuizzenDinosaurier");

        // Renamed file with unique ID 57 still matches by unique ID fallback.
        let renamed_map = Installed {
            file: "custom_map.gme".into(),
            size: 10,
            header: Some(GmeHeader {
                id: 57,
                date: Some("20130417".into()),
                language: None,
            }),
        };
        assert_eq!(c.match_installed(&renamed_map).unwrap().name, "Weltkarte");
        assert!(renamed_map.outdated(&c));

        // Renamed file with shared ID 68 refuses to guess.
        let unknown_68 = Installed {
            file: "something_else.gme".into(),
            size: 10,
            header: Some(GmeHeader {
                id: 68,
                date: Some("20180101".into()),
                language: None,
            }),
        };
        assert!(c.match_installed(&unknown_68).is_none());

        // Umlaut + alias search ("wieso bauernhof" -> "WWW Bauernhof").
        assert_eq!(c.search("wieso bauernhof")[0].name, "WWW Bauernhof");
        assert_eq!(c.search("dinosaurier")[0].name, "WissenQuizzenDinosaurier");
    }

    #[test]
    fn article_numbers_for_covers() {
        let html = concat!(
            r#"<a href="https://x/tiptoi%C2%AE_Audiodateien/Audiodateien_Puzzle">Puzzle</a>"#,
            r#"<a href="https://x/tiptoi%C2%AE_Audiodateien/P/tiptoi%C2%AE_Audiodatei_Puzzle_Im_Einsatz_00130">x</a>"#,
            r#"<a href="https://x/tiptoi%C2%AE_Audiodateien/W/tiptoi%C2%AE_Wieso?_Weshalb?_Warum?_Auf_dem_Bauernhof_00562">x</a>"#,
            r#"<a href="https://x/tiptoi%C2%AE_Audiodateien/L/tiptoi%C2%AE_Lern_mit_mir!_Mathe_1._Klasse_41803_und_00222">x</a>"#,
            r#"<a href="https://x/tiptoi%C2%AE_Audiodateien/Q/Wissen_und_Quizzen:_Die_Musikinstrumente_00111">x</a>"#,
            r#"<a href="https://x/tiptoi%C2%AE_Audiodateien/G/Abenteuer_Gro%C3%9Fwerden:_Liv_00333">x</a>"#,
        );
        let a = parse_articles(html);
        assert_eq!(a.len(), 5);
        assert_eq!(a.for_title("Puzzle Einsatz"), Some("00130"));
        assert_eq!(a.for_title("WWW Bauernhof"), Some("00562"));
        assert_eq!(a.for_title("Lern_mit_mir_Mathe_Klasse_1_RL"), Some("00222"));
        assert_eq!(a.for_title("Lern mit mir - Mathe - Klasse 2"), None);
        assert_eq!(a.for_title("WissenQuizzen1"), None);
        assert_eq!(a.for_title("Abenteuer_Grosswerden_Liv"), Some("00333"));
        assert_eq!(cover_url("00130"), format!("{COVER_URL}/00130.jpg"));
        assert_eq!(catalog_text(b"M\xe4rchen"), "Märchen");
        assert_eq!(catalog_text("Märchen".as_bytes()), "Märchen");
    }

    #[test]
    fn revisions_log_and_gme_headers() {
        let mut log = Vec::new();
        for v in ["SER00001", "N0038MT", "GERMAN", "3202N"] {
            let mut r = v.as_bytes().to_vec();
            r.resize(16, 0xFF);
            log.extend(r);
        }
        let l = parse_log(&log);
        assert_eq!(l.serial, "SER00001");
        assert_eq!(l.rev, PenRev::Rev3);
        assert_eq!(l.fw_number(), Some(38));
        assert!(!l.rev.supports_create());
        assert_eq!(l.rev.firmware_target_file(&l.language), "Update3202MT.upd");

        // All 14 revisions.
        assert_eq!(PenRev::detect("1", "1100", "3201"), PenRev::Rev1);
        assert_eq!(PenRev::detect("1", "N0038", "3202N"), PenRev::Rev2);
        assert_eq!(PenRev::detect("1", "N0038MT", "3202N"), PenRev::Rev3);
        assert_eq!(PenRev::detect("1", "2FE001", "3203L"), PenRev::Rev4);
        assert_eq!(PenRev::detect("1", "2GE001", "3203L"), PenRev::Rev5);
        assert_eq!(PenRev::detect("1", "3GE001", "3203L"), PenRev::Rev6);
        assert_eq!(PenRev::detect("1", "4GN001", "3203L"), PenRev::Rev7);
        assert_eq!(PenRev::detect("1", "4GE001", "3203L"), PenRev::Rev8);
        assert_eq!(PenRev::detect("1", "5GN001", "3203L"), PenRev::Rev9);
        assert_eq!(PenRev::detect("1", "5GE001", "3203L"), PenRev::Rev10);
        assert_eq!(PenRev::detect("1", "3FE001", "3203L"), PenRev::Rev11);
        assert_eq!(PenRev::detect("1", "6GE020", "AK3750C"), PenRev::Rev12);
        assert_eq!(PenRev::detect("U1", "5GE001", "3203L"), PenRev::Rev13);
        assert_eq!(PenRev::detect("1", "7GE010", "AK3750C"), PenRev::Rev14);

        assert!(PenRev::Rev12.supports_create());
        assert!(!PenRev::Rev13.supports_create());
        assert!(!PenRev::Rev14.supports_create());
        assert_eq!(PenRev::Rev12.firmware_target_file("GERMAN"), "Update6E.upd");
        assert_eq!(PenRev::Rev14.firmware_target_file("FRENCH"), "Update7FE.upd");

        // Text log fallback.
        let txt = parse_log(b"SERIAL=S99\nFIRMWARE=6GE021\nLANGUAGE=FRENCH\nBUILD=AK3750C\n");
        assert_eq!(txt.rev, PenRev::Rev12);
        assert_eq!(txt.rev.firmware_target_file(&txt.language), "Update6E_fr.upd");

        // .gme header offsets 0x52 and 0x51 fallback.
        let mut h = vec![0u8; 0x100];
        h[0x14..0x18].copy_from_slice(&57u32.to_le_bytes());
        let t = b"1CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.10.090120130417GERMAN";
        h[0x20..0x20 + t.len()].copy_from_slice(t);
        let g = parse_gme_header(&h).unwrap();
        assert_eq!((g.id, g.date.as_deref(), g.language.as_deref()), (57, Some("20130417"), Some("GERMAN")));

        let mut h2 = vec![0u8; 0x100];
        h2[0x14..0x18].copy_from_slice(&6u32.to_le_bytes());
        let t2 = b"0CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.3.022420100408";
        h2[0x20..0x20 + t2.len()].copy_from_slice(t2);
        assert_eq!(parse_gme_header(&h2).unwrap().date.as_deref(), Some("20100408"));
        assert!(parse_gme_header(&[0u8; 0x100]).is_none());
    }

    #[test]
    fn firmware_gate_and_byte_sum() {
        let c = parse_catalog(CSV);
        let fw = c.firmware.unwrap();
        let mk = |rev, f: &str| TiptoiPen {
            root: "/x".into(),
            log: PenLog {
                firmware: f.into(),
                language: "GERMAN".into(),
                rev,
                ..Default::default()
            },
            fw_target: String::new(),
            space_at_open: None,
        };
        assert_eq!(
            mk(PenRev::Rev12, "6GE020").firmware_status(Some(&fw)),
            FirmwareStatus::UpdateAvailable {
                pen_fw: "6GE020".into(),
                new_fw: "6GE027".into(),
                target_file: "Update6E.upd".into(),
            }
        );
        assert_eq!(
            mk(PenRev::Rev12, "6GE027").firmware_status(Some(&fw)),
            FirmwareStatus::UpToDate { pen_fw: "6GE027".into() }
        );
        assert!(matches!(
            mk(PenRev::Rev3, "N0038MT").firmware_status(Some(&fw)),
            FirmwareStatus::DifferentGeneration { .. }
        ));
        // A French Rev12 pen never gets the German image.
        assert!(matches!(
            mk(PenRev::Rev12, "6FE020").firmware_status(Some(&fw)),
            FirmwareStatus::DifferentGeneration { .. }
        ));
        assert_eq!(firmware_byte_sum(&[200, 100]), 300);
    }

    #[test]
    fn damaged_titles_are_found() {
        let d = tempfile::tempdir().unwrap();
        let mut b = vec![0u8; 3 << 20];
        b[0x14..0x18].copy_from_slice(&57u32.to_le_bytes());
        let h = b"1CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.10.090120130417GERMAN";
        b[0x20..0x20 + h.len()].copy_from_slice(h);
        for (i, x) in b.iter_mut().enumerate().skip(0x100) {
            *x = (i * 7) as u8;
        }
        let sum = b.iter().fold(0u32, |s, &x| s.wrapping_add(x as u32));
        let mut good = b.clone();
        good.extend(sum.to_le_bytes());
        let write = |name: &str, data: &[u8]| {
            let p = d.path().join(name);
            fs::write(&p, data).unwrap();
            p
        };
        assert_eq!(check_gme(&write("ok.gme", &good), |_| true), None);
        assert_eq!(check_gme(&write("cut.gme", &good[..good.len() - 1000]), |_| true), Some(Damage::Checksum));
        let mut flipped = good.clone();
        flipped[2 << 20] ^= 1;
        assert_eq!(check_gme(&write("flip.gme", &flipped), |_| true), Some(Damage::Checksum));
        assert_eq!(check_gme(&write("zero.gme", &vec![0u8; 4096]), |_| true), Some(Damage::NoHeader));
        assert_eq!(check_gme(&write("empty.gme", &[]), |_| true), Some(Damage::NoHeader));
        assert!(matches!(check_gme(&d.path().join("missing.gme"), |_| true), Some(Damage::Unreadable(_))));
    }

    #[test]
    fn odd_bytes_and_names_stay_harmless() {
        assert_eq!(percent_decode("%aä_00123"), "%aä_00123");
        assert_eq!(percent_decode("M%C3%A4rchen%2"), "Märchen%2");
        assert_eq!(parse_fw_number("6GE0\u{FFFD}1"), None);
        assert_eq!(parse_fw_number("ä"), None);
        assert_eq!(parse_fw_number("6GE027"), Some(27));
        assert_eq!(backup_folder("../../Desktop"), "______Desktop");
        assert_eq!(backup_folder(""), "pen");
        assert_eq!(backup_folder("SER_R3-1"), "SER_R3-1");

        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("S1/20260101-000000")).unwrap();
        fs::create_dir_all(d.path().join("S1/20260102-000000.partial")).unwrap();
        assert_eq!(list_backups(d.path(), "S1"), vec![d.path().join("S1/20260101-000000")]);
    }

    #[test]
    fn verified_write_junk_clean_and_dedup_backups() {
        let t = tempfile::tempdir().unwrap();
        let pen_dir = t.path().join("tiptoi");
        fs::create_dir_all(pen_dir.join(".Spotlight-V100")).unwrap();
        fs::write(pen_dir.join(".Spotlight-V100/x"), b"junk").unwrap();
        fs::write(pen_dir.join("._Weltkarte.gme"), b"macjunk").unwrap();
        fs::write(pen_dir.join("stale.gme.part"), b"partial").unwrap();

        let src_gme = t.path().join("Weltkarte.gme");
        let mut payload = vec![0u8; 4096];
        payload[0x14..0x18].copy_from_slice(&57u32.to_le_bytes());
        let hdr = b"1CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.10.090120130417GERMAN";
        payload[0x20..0x20 + hdr.len()].copy_from_slice(hdr);
        let sum = payload.iter().fold(0u32, |s, &x| s.wrapping_add(x as u32));
        payload.extend(sum.to_le_bytes());
        fs::write(&src_gme, &payload).unwrap();

        let pen = TiptoiPen {
            root: pen_dir.clone(),
            log: PenLog {
                serial: "PEN1".into(),
                rev: PenRev::Rev3,
                ..Default::default()
            },
            fw_target: String::new(),
            space_at_open: None,
        };
        let sink = NullSink;
        let tid = crate::progress::next_task_id();
        assert!(pen.import_local_gme(&src_gme, &sink, tid).is_ok());
        assert!(pen_dir.join("Weltkarte.gme").is_file());

        // Protected names are refused.
        assert!(pen.put_verified(&src_gme, "system.gme", &sink, tid, None).is_err());
        assert!(pen.delete("songs.gme").is_err());

        let (cleaned, bytes) = pen.clean_junk().unwrap();
        assert_eq!(cleaned, 3);
        assert!(bytes >= 11);
        assert!(pen.junk_files().is_empty());

        let bk_root = t.path().join("bk");
        let b1 = backup_with_progress(&pen, &bk_root, &sink, tid).unwrap();
        let prev = bk_root.join("PEN1/20000101-000000");
        fs::rename(&b1, &prev).unwrap();
        let b2 = backup_with_progress(&pen, &bk_root, &sink, tid).unwrap();
        assert_ne!(prev, b2);
        assert!(b2.join("Weltkarte.gme").is_file());

        // Restore missing after delete.
        pen.delete("Weltkarte.gme").unwrap();
        assert!(!pen_dir.join("Weltkarte.gme").exists());
        let restored = restore_with_progress(&pen, &b2, false, &sink, tid).unwrap();
        assert_eq!(restored, vec!["Weltkarte.gme"]);
        assert_eq!(fs::read(pen_dir.join("Weltkarte.gme")).unwrap(), payload);
    }

    #[test]
    fn backup_reads_pen_and_cancels_cleanly() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        struct Sink {
            phases: Mutex<Vec<Phase>>,
            bytes: AtomicU64,
            cancel: AtomicBool,
        }
        impl ProgressSink for Sink {
            fn emit(&self, ev: crate::progress::ProgressEvent) {
                match ev {
                    crate::progress::ProgressEvent::Phase { phase, .. } => self.phases.lock().unwrap().push(phase),
                    crate::progress::ProgressEvent::Advance { delta, .. }
                        if self.bytes.fetch_add(delta, Ordering::Relaxed) + delta >= (1 << 20) =>
                    {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            fn is_cancelled(&self) -> bool { self.cancel.load(Ordering::Relaxed) }
        }
        let t = tempfile::tempdir().unwrap();
        let pen_dir = t.path().join("pen");
        fs::create_dir_all(&pen_dir).unwrap();
        fs::write(pen_dir.join("Big.gme"), vec![0x42u8; 2 << 20]).unwrap();
        let pen = TiptoiPen {
            root: pen_dir,
            log: PenLog { serial: "PEN2".into(), rev: PenRev::Rev3, ..Default::default() },
            fw_target: String::new(),
            space_at_open: None,
        };
        let bk_root = t.path().join("bk");
        let sink = Sink { phases: Mutex::default(), bytes: AtomicU64::new(0), cancel: AtomicBool::new(false) };
        assert!(backup_with_progress(&pen, &bk_root, &sink, crate::progress::next_task_id()).is_err());
        let phases = sink.phases.lock().unwrap();
        assert!(phases.contains(&Phase::ReadingPen) && !phases.contains(&Phase::WritingToPen), "{phases:?}");
        assert!(fs::read_dir(bk_root.join("PEN2")).into_iter().flatten().next().is_none());
    }
}
