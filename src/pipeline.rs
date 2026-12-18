//! Transfers as a pipeline: up to `parallel` items download (and unpack) at once, and one writer
//! puts each finished item onto the pen while the others keep downloading. Items can join a run
//! that is already going. Writing stays one at a time per pen (`pen::write_lock`).

use anyhow::Result;
use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinSet;

#[derive(Debug, Default)]
pub struct Outcome {
    /// Keys of the items written to the pen, in the order they finished.
    pub done: Vec<String>,
    /// Keys and errors of the items that failed, downloading or writing.
    pub failed: Vec<(String, String)>,
}

/// Runs `first`, then whatever arrives on `more`, until nothing is downloading, waiting or being
/// written. An item whose key is already in this run is skipped. `write` runs on one blocking
/// thread, so it may block on USB I/O; on cancel, running downloads stop and `write` sees
/// `cancelled()` for whatever is still queued.
pub async fn run<I, D, F, Fut, W>(
    first: Vec<I>,
    more: Option<UnboundedReceiver<I>>,
    parallel: usize,
    key: impl Fn(&I) -> String,
    cancelled: impl Fn() -> bool,
    fetch: F,
    write: W,
) -> Outcome
where
    I: Send + 'static,
    D: Send + 'static,
    F: Fn(I) -> Fut,
    Fut: Future<Output = Result<D>> + Send + 'static,
    W: FnMut(D) -> Result<()> + Send + 'static,
{
    let slots = Arc::new(tokio::sync::Semaphore::new(parallel.max(1)));
    run_with_slots(first, more, slots, key, cancelled, fetch, write).await
}

/// Same as `run`, sharing a download semaphore across multiple active runs.
pub async fn run_with_slots<I, D, F, Fut, W>(
    first: Vec<I>,
    mut more: Option<UnboundedReceiver<I>>,
    slots: Arc<tokio::sync::Semaphore>,
    key: impl Fn(&I) -> String,
    cancelled: impl Fn() -> bool,
    fetch: F,
    write: W,
) -> Outcome
where
    I: Send + 'static,
    D: Send + 'static,
    F: Fn(I) -> Fut,
    Fut: Future<Output = Result<D>> + Send + 'static,
    W: FnMut(D) -> Result<()> + Send + 'static,
{
    let mut fetches: JoinSet<(String, Result<D>)> = JoinSet::new();
    let mut seen = HashSet::new();
    let (to_writer, mut writer_rx) = mpsc::unbounded_channel::<(String, D)>();
    let (written_tx, mut written) = mpsc::unbounded_channel::<(String, Result<()>)>();
    let writer = tokio::task::spawn_blocking(move || {
        let mut write = write;
        while let Some((k, d)) = writer_rx.blocking_recv() {
            // A panic in one write fails that item; the writer goes on with the rest.
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(d)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("writing failed unexpectedly")));
            let _ = written_tx.send((k, res));
        }
    });

    let mut spawn = |fetches: &mut JoinSet<(String, Result<D>)>, item: I| {
        let k = key(&item);
        if !seen.insert(k.clone()) {
            return;
        }
        let fut = fetch(item);
        let slots = slots.clone();
        fetches.spawn(async move {
            let _slot = slots.acquire_owned().await;
            (k, fut.await)
        });
    };
    for item in first {
        spawn(&mut fetches, item);
    }

    let mut out = Outcome::default();
    let mut writing = 0usize;
    loop {
        if cancelled() {
            fetches.abort_all();
            break;
        }
        if fetches.is_empty() && writing == 0 {
            // Idle: take what is still waiting, else stop taking more and finish.
            let Some(mut rx) = more.take() else { break };
            rx.close();
            let mut got = false;
            while let Ok(item) = rx.try_recv() {
                spawn(&mut fetches, item);
                got = true;
            }
            if !got {
                break;
            }
            continue;
        }
        tokio::select! {
            item = async { more.as_mut().unwrap().recv().await }, if more.is_some() => match item {
                Some(item) => spawn(&mut fetches, item),
                None => more = None,
            },
            Some(res) = fetches.join_next(), if !fetches.is_empty() => match res {
                Ok((k, Ok(d))) => {
                    writing += 1;
                    let _ = to_writer.send((k, d));
                }
                Ok((k, Err(e))) => out.failed.push((k, format!("{e:#}"))),
                Err(e) if e.is_cancelled() => {}
                Err(e) => out.failed.push(("?".into(), format!("download task failed: {e}"))),
            },
            res = written.recv(), if writing > 0 => match res {
                Some((k, res)) => {
                    writing -= 1;
                    match res {
                        Ok(()) => out.done.push(k),
                        Err(e) => out.failed.push((k, format!("{e:#}"))),
                    }
                }
                // The writer is gone: nothing more will be written.
                None => {
                    out.failed.push(("?".into(), format!("{writing} item(s) not written: the writer stopped")));
                    fetches.abort_all();
                    break;
                }
            },
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
    drop(to_writer);
    let _ = writer.await;
    while let Ok((k, res)) = written.try_recv() {
        match res {
            Ok(()) => out.done.push(k),
            Err(e) => out.failed.push((k, format!("{e:#}"))),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn downloads_overlap_writes_stay_single_and_late_items_join() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let writing_now = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::unbounded_channel();
        let fetch = {
            let (active, peak) = (active.clone(), peak.clone());
            move |n: u32| {
                let (active, peak) = (active.clone(), peak.clone());
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    if n == 3 { anyhow::bail!("server said no") } else { Ok(n) }
                }
            }
        };
        let write = {
            let (writes, writing_now) = (writes.clone(), writing_now.clone());
            move |n: u32| {
                assert_eq!(writing_now.fetch_add(1, Ordering::SeqCst), 0, "two writes at once");
                std::thread::sleep(Duration::from_millis(20));
                writes.lock().unwrap().push(n);
                writing_now.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        };
        // Two more arrive while the first ones run, one of them a duplicate.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            tx.send(5).unwrap();
            tx.send(1).unwrap();
            tx.send(6).unwrap();
        });
        let t0 = Instant::now();
        let out = run(vec![1, 2, 3, 4], Some(rx), 3, |n| n.to_string(), || false, fetch, write).await;
        let mut done = out.done.clone();
        done.sort();
        assert_eq!(done, ["1", "2", "4", "5", "6"]);
        assert_eq!(out.failed.len(), 1);
        assert_eq!(out.failed[0].0, "3");
        assert_eq!(peak.load(Ordering::SeqCst), 3, "three downloads at once");
        assert_eq!(writes.lock().unwrap().len(), 5);
        // Serial would be 6 x 40 ms downloads + 5 x 20 ms writes = 340 ms.
        assert!(t0.elapsed() < Duration::from_millis(400), "{:?}", t0.elapsed());
    }

    #[tokio::test]
    async fn a_panicking_write_fails_that_item_only() {
        let fetch = |n: u32| async move { Ok(n) };
        let write = |n: u32| {
            if n == 2 {
                panic!("boom");
            }
            Ok(())
        };
        let out = run(vec![1, 2, 3], None, 2, |n| n.to_string(), || false, fetch, write).await;
        let mut done = out.done.clone();
        done.sort();
        assert_eq!(done, ["1", "3"]);
        assert_eq!(out.failed.len(), 1);
        assert_eq!(out.failed[0].0, "2");
    }

    #[test]
    fn an_aborted_task_is_reported_finished() {
        use crate::progress::{ProgressEvent, ProgressSink, Unfinished};
        struct Rec(Mutex<Vec<ProgressEvent>>);
        impl ProgressSink for Rec {
            fn emit(&self, e: ProgressEvent) {
                self.0.lock().unwrap().push(e);
            }
            fn is_cancelled(&self) -> bool {
                false
            }
        }
        let rec = Arc::new(Rec(Mutex::new(Vec::new())));
        let sink: Arc<dyn ProgressSink> = rec.clone();
        drop(Unfinished::new(&sink, 7));
        Unfinished::new(&sink, 8).done();
        let ev = rec.0.lock().unwrap();
        assert_eq!(ev.len(), 1);
        assert!(matches!(&ev[0], ProgressEvent::Finish { id: 7, ok: false, .. }));
    }

    #[tokio::test]
    async fn cancel_stops_downloads_and_queued_writes() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        let fetch = move |n: u32| {
            let s = s.clone();
            async move {
                if n > 1 {
                    s.store(true, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                Ok(n)
            }
        };
        let st = stop.clone();
        let write = move |_n: u32| if st.load(Ordering::SeqCst) { anyhow::bail!("cancelled") } else { Ok(()) };
        let c = stop.clone();
        let t0 = Instant::now();
        let out = run(vec![1, 2, 3], None, 3, |n| n.to_string(), move || c.load(Ordering::SeqCst), fetch, write).await;
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(out.done.len() <= 1);
    }
}
