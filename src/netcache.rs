//! Daily JSON cache for server listings, so publishers see at most one sweep per day (ADR 0013).

use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::future::Future;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub const TTL: Duration = Duration::from_secs(24 * 3600);

fn age(p: &Path) -> Option<Duration> {
    SystemTime::now()
        .duration_since(std::fs::metadata(p).ok()?.modified().ok()?)
        .ok()
}

fn load<T: DeserializeOwned>(p: &Path, max_age: Option<Duration>) -> Option<T> {
    if let Some(max) = max_age
        && age(p)? >= max
    {
        return None;
    }
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Cached value if younger than a day, else `fetch`; a stale copy is used when the server fails,
/// and the server is not asked again until a day after that attempt.
pub async fn daily<T, F, Fut>(name: &str, refresh: bool, fetch: F) -> Result<T>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    daily_in(&crate::sync::cache_dir(), name, refresh, fetch).await
}

async fn daily_in<T, F, Fut>(dir: &Path, name: &str, refresh: bool, fetch: F) -> Result<T>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let data = dir.join(format!("{name}.json"));
    let tried = dir.join(format!("{name}.tried"));
    if !refresh {
        if let Some(v) = load(&data, Some(TTL)) {
            return Ok(v);
        }
        if age(&tried).is_some_and(|a| a < TTL)
            && let Some(v) = load(&data, None)
        {
            return Ok(v);
        }
    }
    let _ = std::fs::write(&tried, b"");
    match fetch().await {
        Ok(v) => {
            if let Ok(b) = serde_json::to_vec(&v) {
                let _ = std::fs::write(&data, b);
            }
            Ok(v)
        }
        Err(e) => match load(&data, None) {
            Some(v) => {
                eprintln!("warning: using cached {name}: {e:#}");
                Ok(v)
            }
            None => Err(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn backdate(p: &Path, by: Duration) {
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_modified(SystemTime::now() - by).unwrap();
    }

    async fn get(dir: &Path, refresh: bool, calls: &Cell<u32>, answer: Result<u32>) -> Result<u32> {
        daily_in(dir, "list", refresh, || async {
            calls.set(calls.get() + 1);
            answer
        })
        .await
    }

    #[tokio::test]
    async fn asks_the_server_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Cell::new(0);
        assert_eq!(get(dir.path(), false, &calls, Ok(1)).await.unwrap(), 1);
        assert_eq!(get(dir.path(), false, &calls, Ok(2)).await.unwrap(), 1);
        assert_eq!(calls.get(), 1);

        backdate(&dir.path().join("list.json"), TTL);
        backdate(&dir.path().join("list.tried"), TTL);
        assert_eq!(get(dir.path(), false, &calls, Ok(3)).await.unwrap(), 3);
        assert_eq!(calls.get(), 2);
    }

    #[tokio::test]
    async fn refresh_asks_right_away() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Cell::new(0);
        get(dir.path(), false, &calls, Ok(1)).await.unwrap();
        assert_eq!(get(dir.path(), true, &calls, Ok(2)).await.unwrap(), 2);
        assert_eq!(calls.get(), 2);
    }

    #[tokio::test]
    async fn failure_keeps_the_old_list_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Cell::new(0);
        get(dir.path(), false, &calls, Ok(1)).await.unwrap();
        backdate(&dir.path().join("list.json"), TTL * 2);
        backdate(&dir.path().join("list.tried"), TTL * 2);

        let failed = get(dir.path(), false, &calls, Err(anyhow::anyhow!("down"))).await;
        assert_eq!(failed.unwrap(), 1);
        assert_eq!(calls.get(), 2);
        // Within a day of the failed attempt the server is left alone.
        assert_eq!(get(dir.path(), false, &calls, Ok(5)).await.unwrap(), 1);
        assert_eq!(calls.get(), 2);
    }

    #[tokio::test]
    async fn failure_without_a_cache_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Cell::new(0);
        assert!(get(dir.path(), false, &calls, Err(anyhow::anyhow!("down"))).await.is_err());
        // Nothing to fall back on, so the next call asks again.
        assert_eq!(get(dir.path(), false, &calls, Ok(7)).await.unwrap(), 7);
    }
}
