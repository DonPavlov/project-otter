//! Bluetooth LE link of the "Lumi"/video tab: the pen notifies on char 0000fff1 with
//!   0xAA <total> <index> <utf-8 chunk>   chunks of a URL (.mp4 = video, else web page)
//!   0xBB 0xB1                             pen shutting down
//!   0xBB 0xA1                             keep-alive
//!   0xCC <mid hi> <mid lo> ...            book MID

use anyhow::{Context, Result, bail};
use btleplug::api::{Central, Manager as _, Peripheral as _, ScanFilter};
use btleplug::platform::{Manager, Peripheral};
use futures_util::StreamExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

const TX_CHAR: Uuid = Uuid::from_u128(0x0000fff1_0000_1000_8000_00805f9b34fb);

#[derive(Debug, Clone)]
pub enum BleEvent {
    Status(String),
    Connected(String),
    Disconnected,
    Url { url: String, is_video: bool },
    BookMid(String),
    Error(String),
}

async fn find_pen(
    adapter: &btleplug::platform::Adapter,
    name_filter: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Option<(String, Peripheral)>> {
    adapter.start_scan(ScanFilter::default()).await?;
    for _ in 0..30 {
        if cancel.load(Ordering::Relaxed) {
            adapter.stop_scan().await.ok();
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut pens = vec![];
        for p in adapter.peripherals().await? {
            let name = p
                .properties()
                .await?
                .and_then(|pr| pr.local_name)
                .unwrap_or_default();
            let is_pen = name.to_lowercase().starts_with("bookii");
            if is_pen && name_filter.map(|f| name.contains(f)).unwrap_or(true) {
                pens.push((name, p));
            }
        }
        match pens.len() {
            0 => continue,
            1 => {
                adapter.stop_scan().await.ok();
                return Ok(Some(pens.remove(0)));
            }
            _ => {
                adapter.stop_scan().await.ok();
                bail!(
                    "several pens in range, choose one with --name: {}",
                    pens.iter()
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
    }
    adapter.stop_scan().await.ok();
    bail!("no pen found via Bluetooth (switch it on, keep it close)")
}

pub fn normalize_url(raw: &str) -> (String, bool) {
    let mut url = raw.trim().trim_start_matches('/').to_string();
    let is_video = url.ends_with(".mp4");
    if is_video && let Some(i) = url.find(':') {
        url = format!("http{}", &url[i..]);
    }
    (url, is_video)
}

pub fn open_safe_url(url: &str) {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return;
    }
    let clean = parsed.as_str();
    if clean.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return;
    }
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(clean).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(clean).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", clean])
        .spawn();
}

pub async fn listen_events<F>(
    name_filter: Option<String>,
    auto_open: bool,
    cancel: Arc<AtomicBool>,
    mut on_event: F,
) -> Result<()>
where
    F: FnMut(BleEvent) + Send,
{
    let manager = Manager::new().await?;
    let adapter = manager
        .adapters()
        .await?
        .into_iter()
        .next()
        .context("no Bluetooth adapter")?;
    while !cancel.load(Ordering::Relaxed) {
        on_event(BleEvent::Status(
            "Scanning for the pen via Bluetooth…".into(),
        ));
        let found = match find_pen(&adapter, name_filter.as_deref(), &cancel).await {
            Ok(Some(pair)) => pair,
            Ok(None) => break,
            Err(e) => {
                on_event(BleEvent::Error(format!("{e:#}")));
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };
        let (name, pen) = found;
        if let Err(e) = pen.connect().await.context("connecting") {
            on_event(BleEvent::Error(format!("{name}: {e:#}")));
            continue;
        }
        if let Err(e) = pen.discover_services().await {
            on_event(BleEvent::Error(format!("{name}: {e:#}")));
            let _ = pen.disconnect().await;
            continue;
        }
        let Some(ch) = pen
            .characteristics()
            .into_iter()
            .find(|c| c.uuid == TX_CHAR)
        else {
            on_event(BleEvent::Error(format!(
                "{name}: missing fff1 characteristic"
            )));
            let _ = pen.disconnect().await;
            continue;
        };
        if let Err(e) = pen.subscribe(&ch).await {
            on_event(BleEvent::Error(format!("{name}: {e:#}")));
            let _ = pen.disconnect().await;
            continue;
        }
        on_event(BleEvent::Connected(name));
        let mut notes = pen.notifications().await?;
        let mut url = String::new();
        let mut oversized = false;
        while !cancel.load(Ordering::Relaxed) {
            let n = tokio::select! {
                n = notes.next() => n,
                _ = tokio::time::sleep(Duration::from_secs(5)) => {
                    if cancel.load(Ordering::Relaxed) || !pen.is_connected().await.unwrap_or(false) {
                        None
                    } else {
                        continue;
                    }
                }
            };
            let Some(n) = n else { break };
            let v = n.value;
            match v.first() {
                Some(0xAA) if v.len() >= 3 => {
                    let (total, idx) = (v[1], v[2]);
                    if idx == 0 {
                        url.clear();
                        oversized = false;
                    }
                    if !oversized {
                        let chunk = String::from_utf8_lossy(&v[3..]);
                        if url.len().saturating_add(chunk.len()) > 4096 {
                            oversized = true;
                            url.clear();
                        } else {
                            url.push_str(&chunk);
                        }
                    }
                    if u16::from(idx) + 1 == u16::from(total) {
                        if oversized {
                            on_event(BleEvent::Status(
                                "Ignored oversized BLE URL (>4 KiB)".into(),
                            ));
                            oversized = false;
                        } else {
                            let (norm, is_video) = normalize_url(&url);
                            if auto_open {
                                open_safe_url(&norm);
                            }
                            on_event(BleEvent::Url {
                                url: norm,
                                is_video,
                            });
                        }
                        url.clear();
                    }
                }
                Some(0xBB) if v.get(1) == Some(&0xB1) => {
                    on_event(BleEvent::Status("Pen is shutting down".into()));
                    break;
                }
                Some(0xBB) => {}
                Some(0xCC) if v.len() >= 3 => {
                    let mid = format!("{:05}", u16::from_be_bytes([v[1], v[2]]));
                    on_event(BleEvent::BookMid(mid));
                }
                _ => on_event(BleEvent::Status(format!("Unknown packet {v:02x?}"))),
            }
        }
        let _ = pen.disconnect().await;
        on_event(BleEvent::Disconnected);
    }
    Ok(())
}

pub async fn listen(name_filter: Option<String>, open: bool) -> Result<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    listen_events(name_filter, open, cancel, |ev| match ev {
        BleEvent::Status(s) => eprintln!("{s}"),
        BleEvent::Connected(n) => {
            eprintln!("connected to {n}, tap a video/link code (Ctrl+C to stop)")
        }
        BleEvent::Disconnected => eprintln!("disconnected, scanning again…"),
        BleEvent::Url { url, is_video } => {
            if is_video {
                println!("video: {url}");
            } else {
                println!("link:  {url}");
            }
        }
        BleEvent::BookMid(m) => println!("book MID {m}"),
        BleEvent::Error(e) => eprintln!("ble error: {e}"),
    })
    .await
}
