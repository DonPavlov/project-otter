//! Otter's config and cache folders; `OTTER_HOME` moves both (tests, portable use).

use std::path::PathBuf;

fn home() -> Option<PathBuf> {
    std::env::var_os("OTTER_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn config_dir() -> PathBuf {
    home().map(|h| h.join("config")).unwrap_or_else(|| {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("otter")
    })
}

pub fn cache_dir() -> PathBuf {
    home().map(|h| h.join("cache")).unwrap_or_else(|| {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("otter")
    })
}
