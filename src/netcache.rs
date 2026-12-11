//! Daily JSON cache for server listings, so publishers see at most one sweep per day (ADR 0013).

use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

pub const TTL: Duration = Duration::from_secs(24 * 3600);

fn path(name: &str) -> PathBuf {
    crate::sync::cache_dir().join(format!("{name}.json"))
}

fn load<T: DeserializeOwned>(name: &str, max_age: Option<Duration>) -> Option<T> {
    let p = path(name);
    if let Some(max) = max_age {
        let age = SystemTime::now()
            .duration_since(std::fs::metadata(&p).ok()?.modified().ok()?)
            .ok()?;
        if age >= max {
            return None;
        }
    }
    serde_json::from_slice(&std::fs::read(&p).ok()?).ok()
}

/// Cached value if younger than a day, else `fetch`; a stale copy is used when the server fails.
pub async fn daily<T, F, Fut>(name: &str, refresh: bool, fetch: F) -> Result<T>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    if !refresh && let Some(v) = load(name, Some(TTL)) {
        return Ok(v);
    }
    match fetch().await {
        Ok(v) => {
            if let Ok(b) = serde_json::to_vec(&v) {
                let _ = std::fs::write(path(name), b);
            }
            Ok(v)
        }
        Err(e) => match load(name, None) {
            Some(v) => {
                eprintln!("warning: using cached {name}: {e:#}");
                Ok(v)
            }
            None => Err(e),
        },
    }
}

/// Forces the next lookup of `name` to ask the server.
pub fn invalidate(name: &str) {
    let _ = std::fs::remove_file(path(name));
}
