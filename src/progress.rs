use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

pub type TaskId = u64;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_task_id() -> TaskId {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Phase {
    Queued,
    Connecting,
    FetchingCatalog,
    CheckingSizes,
    Downloading {
        segments: usize,
    },
    Joining,
    ExtractingZip,
    Verifying,
    /// Copying from the pen (backups): the pen is only read.
    ReadingPen,
    WritingToPen,
    FlushingFlash,
    Retrying {
        attempt: u64,
        max: u64,
        reason: String,
    },
    Done,
    Failed(String),
    Cancelled,
}

impl Phase {
    pub fn short_label(&self) -> String {
        use crate::lang::{t, tf};
        match self {
            Phase::Queued => t("queued", "wartet").into(),
            Phase::Connecting => t("connecting", "verbinde").into(),
            Phase::FetchingCatalog => t("fetching catalog", "lade Katalog").into(),
            Phase::CheckingSizes => t("checking sizes (HEAD)", "prüfe Größen").into(),
            Phase::Downloading { segments } if *segments > 1 => {
                tf!("downloading ({segments} conns)", "lade ({segments} Verbindungen)")
            }
            Phase::Downloading { .. } => t("downloading", "lade").into(),
            Phase::Joining => t("joining segments", "füge zusammen").into(),
            Phase::ExtractingZip => t("extracting zip", "entpacke zip").into(),
            Phase::Verifying => t("verifying", "prüfe").into(),
            Phase::ReadingPen => t("reading the pen", "lese vom Stift").into(),
            Phase::WritingToPen => t("writing to pen", "schreibe auf den Stift").into(),
            Phase::FlushingFlash => t("flushing pen flash (fsync)", "schreibe Puffer (fsync)").into(),
            Phase::Retrying {
                attempt,
                max,
                reason,
            } => tf!("retry {attempt}/{max}: {reason}", "Versuch {attempt}/{max}: {reason}"),
            Phase::Done => t("done", "fertig").into(),
            Phase::Failed(e) => tf!("failed: {e}", "fehlgeschlagen: {e}"),
            Phase::Cancelled => t("cancelled", "abgebrochen").into(),
        }
    }

    #[allow(dead_code)]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Phase::Done | Phase::Failed(_) | Phase::Cancelled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub enum ProgressEvent {
    Start {
        id: TaskId,
        label: String,
        total: u64,
        phase: Phase,
        #[allow(dead_code)]
        host: Option<String>,
    },
    Phase {
        id: TaskId,
        phase: Phase,
    },
    Length {
        id: TaskId,
        total: u64,
    },
    Advance {
        id: TaskId,
        delta: u64,
    },
    Position {
        id: TaskId,
        pos: u64,
    },
    Finish {
        id: TaskId,
        ok: bool,
        message: String,
    },
    Log {
        level: LogLevel,
        message: String,
    },
}

pub trait ProgressSink: Send + Sync {
    fn emit(&self, event: ProgressEvent);
    fn is_cancelled(&self) -> bool;
    fn is_mid_cancelled(&self, _mid: &str) -> bool {
        false
    }
}

/// Marks a started task failed if dropped while still open: a download aborted on cancel must not
/// stay "running" in the GUI. Call `done` once the task was finished the normal way.
pub struct Unfinished {
    sink: std::sync::Arc<dyn ProgressSink>,
    id: TaskId,
    open: bool,
}

impl Unfinished {
    pub fn new(sink: &std::sync::Arc<dyn ProgressSink>, id: TaskId) -> Self {
        Unfinished { sink: sink.clone(), id, open: true }
    }

    pub fn done(mut self) {
        self.open = false;
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.open {
            self.sink.finish(self.id, false, "cancelled");
        }
    }
}

impl dyn ProgressSink + '_ {
    pub fn is_job_cancelled(&self, mid: Option<&str>) -> bool {
        self.is_cancelled() || mid.map(|m| self.is_mid_cancelled(m)).unwrap_or(false)
    }
    pub fn start(
        &self,
        label: impl Into<String>,
        total: u64,
        phase: Phase,
        host: Option<String>,
    ) -> TaskId {
        let id = next_task_id();
        self.emit(ProgressEvent::Start {
            id,
            label: label.into(),
            total,
            phase,
            host,
        });
        id
    }

    pub fn set_phase(&self, id: TaskId, phase: Phase) {
        self.emit(ProgressEvent::Phase { id, phase });
    }

    pub fn set_len(&self, id: TaskId, total: u64) {
        self.emit(ProgressEvent::Length { id, total });
    }

    pub fn inc(&self, id: TaskId, delta: u64) {
        self.emit(ProgressEvent::Advance { id, delta });
    }

    pub fn set_pos(&self, id: TaskId, pos: u64) {
        self.emit(ProgressEvent::Position { id, pos });
    }

    pub fn finish(&self, id: TaskId, ok: bool, message: impl Into<String>) {
        self.emit(ProgressEvent::Finish {
            id,
            ok,
            message: message.into(),
        });
    }

    pub fn log(&self, message: impl Into<String>) {
        self.emit(ProgressEvent::Log {
            level: LogLevel::Info,
            message: message.into(),
        });
    }

    pub fn warn(&self, message: impl Into<String>) {
        self.emit(ProgressEvent::Log {
            level: LogLevel::Warn,
            message: message.into(),
        });
    }

    pub fn error(&self, message: impl Into<String>) {
        self.emit(ProgressEvent::Log {
            level: LogLevel::Error,
            message: message.into(),
        });
    }
}

/// Explains why a phase is waiting or moving slowly.
#[allow(dead_code)]
pub fn diagnose_stall(
    phase: &Phase,
    stalled_secs: f32,
    phase_secs: f32,
    speed_bps: f64,
    host: Option<&str>,
) -> Option<String> {
    let target = host.unwrap_or("remote server");
    match phase {
        Phase::FlushingFlash if phase_secs >= 1.0 => Some(format!(
            "Flushing pen NAND flash (fsync on FAT32 USB 2.0, {phase_secs:.1}s elapsed). The SONiX SN95300 controller commits buffers slowly — do not unplug."
        )),
        Phase::Retrying {
            attempt,
            max,
            reason,
        } => Some(format!(
            "Waiting to retry ({attempt}/{max}) after error: {reason}. Progress is preserved via HTTP Range resume."
        )),
        Phase::Downloading { segments } if stalled_secs >= 2.5 => Some(format!(
            "Waiting on {target} — no data for {stalled_secs:.1}s ({segments} Range connections; auto-retry & resume active). High connection counts or local network saturation can stall streams."
        )),
        Phase::Downloading { segments }
            if speed_bps > 0.0 && speed_bps < 250_000.0 && phase_secs >= 4.0 =>
        {
            Some(format!(
                "Slow download ({:.0} KB/s across {segments} connections) from {target} — check local bandwidth or lower connections if throttled.",
                speed_bps / 1000.0
            ))
        }
        Phase::WritingToPen if stalled_secs >= 2.5 => Some(format!(
            "Pen USB flash write stalled for {stalled_secs:.1}s — waiting on SONiX SN95300 FAT32 write buffer."
        )),
        Phase::WritingToPen if speed_bps > 0.0 && speed_bps < 5_000_000.0 && phase_secs >= 4.0 => {
            Some(format!(
                "Writing to pen at {:.1} MB/s — bottleneck is the pen's USB 2.0 NAND flash, not your internet.",
                speed_bps / 1_000_000.0
            ))
        }
        Phase::Connecting | Phase::FetchingCatalog | Phase::CheckingSizes if phase_secs >= 2.5 => {
            Some(format!(
                "Waiting on {target} ({phase_secs:.1}s elapsed). The Tessloff API can take 5-30s to respond."
            ))
        }
        Phase::Joining if phase_secs >= 2.0 => Some(format!(
            "Assembling downloaded segments in local cache ({phase_secs:.1}s elapsed)."
        )),
        Phase::ExtractingZip if stalled_secs >= 2.5 => Some(format!(
            "Extracting Kondoo archive onto pen USB flash ({stalled_secs:.1}s without progress; waiting on flash controller)."
        )),
        _ => None,
    }
}

pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    Some(rest.split('/').next()?.to_string())
}

pub struct CliSink {
    mp: MultiProgress,
    bars: Mutex<HashMap<TaskId, ProgressBar>>,
    cancelled: Arc<AtomicBool>,
}

impl CliSink {
    pub fn new() -> Self {
        Self {
            mp: MultiProgress::new(),
            bars: Mutex::new(HashMap::new()),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Default for CliSink {
    fn default() -> Self {
        Self::new()
    }
}

impl ProgressSink for CliSink {
    fn emit(&self, event: ProgressEvent) {
        match event {
            ProgressEvent::Start {
                id,
                label,
                total,
                phase,
                ..
            } => {
                let pb = self.mp.add(ProgressBar::new(total));
                let style = ProgressStyle::with_template(
                    "{prefix:30!} {bar:28} {bytes:>10}/{total_bytes:10} {bytes_per_sec:>12} {msg}",
                )
                .unwrap();
                pb.set_style(style);
                pb.set_prefix(label);
                pb.set_message(phase.short_label());
                self.bars.lock().unwrap().insert(id, pb);
            }
            ProgressEvent::Phase { id, phase } => {
                if let Some(pb) = self.bars.lock().unwrap().get(&id) {
                    pb.set_message(phase.short_label());
                }
            }
            ProgressEvent::Length { id, total } => {
                if let Some(pb) = self.bars.lock().unwrap().get(&id) {
                    pb.set_length(total);
                }
            }
            ProgressEvent::Advance { id, delta } => {
                if let Some(pb) = self.bars.lock().unwrap().get(&id) {
                    pb.inc(delta);
                }
            }
            ProgressEvent::Position { id, pos } => {
                if let Some(pb) = self.bars.lock().unwrap().get(&id) {
                    pb.set_position(pos);
                }
            }
            ProgressEvent::Finish { id, ok, message } => {
                if let Some(pb) = self.bars.lock().unwrap().remove(&id) {
                    if ok {
                        pb.finish_and_clear();
                    } else {
                        pb.abandon_with_message(message);
                    }
                }
            }
            ProgressEvent::Log { level, message } => {
                let prefix = match level {
                    LogLevel::Info => "",
                    LogLevel::Warn => "warning: ",
                    LogLevel::Error => "error: ",
                };
                let _ = self.mp.println(format!("{prefix}{message}"));
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

pub struct ChannelSink {
    tx: mpsc::Sender<ProgressEvent>,
    cancelled: Arc<AtomicBool>,
    cancelled_mids: Arc<Mutex<HashSet<String>>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl ChannelSink {
    pub fn new(
        tx: mpsc::Sender<ProgressEvent>,
        cancelled: Arc<AtomicBool>,
        cancelled_mids: Arc<Mutex<HashSet<String>>>,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            tx,
            cancelled,
            cancelled_mids,
            wake,
        }
    }
}

impl ProgressSink for ChannelSink {
    fn emit(&self, event: ProgressEvent) {
        let _ = self.tx.send(event);
        if let Some(w) = &self.wake {
            w();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn is_mid_cancelled(&self, mid: &str) -> bool {
        self.cancelled_mids.lock().unwrap().contains(mid)
    }
}

#[allow(dead_code)]
pub struct NullSink;

impl ProgressSink for NullSink {
    fn emit(&self, _event: ProgressEvent) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_fsync_and_server_stalls() {
        let msg = diagnose_stall(&Phase::FlushingFlash, 3.0, 3.0, 0.0, None).unwrap();
        assert!(msg.contains("SONiX"));
        assert!(msg.contains("fsync"));

        let msg = diagnose_stall(
            &Phase::Downloading { segments: 8 },
            4.2,
            10.0,
            0.0,
            Some("www.bookii-streamingservice.de"),
        )
        .unwrap();
        assert!(msg.contains("4.2s"));
        assert!(msg.contains("8 Range connections"));

        assert!(
            diagnose_stall(
                &Phase::Downloading { segments: 8 },
                0.2,
                1.0,
                500_000.0,
                None
            )
            .is_none()
        );
    }
}
