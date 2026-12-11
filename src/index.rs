//! One catalog over both sources: the Tessloff media server and Kondoo's zip downloads.

use crate::api::{Client, Media};
use crate::kondoo;
use anyhow::Result;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Default)]
pub struct Entry {
    pub mid: String,
    pub title: String,
    pub publisher: String,
    pub kind: String,
    /// Media plus downloadable version from the Tessloff server.
    pub tessloff: Option<(Media, i64)>,
    pub kondoo: Option<kondoo::Item>,
}

impl Entry {
    pub fn sources(&self) -> String {
        match (&self.tessloff, &self.kondoo) {
            (Some(_), Some(_)) => "tessloff+kondoo".into(),
            (Some(_), None) => "tessloff".into(),
            (None, Some(_)) => "kondoo".into(),
            _ => "-".into(),
        }
    }
}

const CATALOG_TTL: Duration = Duration::from_secs(24 * 3600);

/// Tessloff catalog, cached for a day because the medias query is slow.
async fn tessloff(api: &Client, refresh: bool) -> Result<(BTreeMap<String, i64>, Vec<Media>)> {
    let path = crate::sync::cache_dir().join("catalog.json");
    if !refresh && let Ok(md) = std::fs::metadata(&path) {
        let fresh = md
            .modified()
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .map(|a| a < CATALOG_TTL);
        if fresh == Some(true)
            && let Ok(v) = serde_json::from_slice(&std::fs::read(&path)?)
        {
            return Ok(v);
        }
    }
    let versions = api.versions().await?;
    let mids: Vec<String> = versions.keys().cloned().collect();
    let medias = api.medias(&mids).await?;
    let v = (versions, medias);
    std::fs::write(&path, serde_json::to_vec(&v)?)?;
    Ok(v)
}

pub async fn build(api: &Client, refresh: bool, with_kondoo: bool) -> Result<Vec<Entry>> {
    let (t, k) = tokio::join!(tessloff(api, refresh), async {
        if with_kondoo {
            kondoo::catalog(api).await.map(Some)
        } else {
            Ok(None)
        }
    });
    let mut map: BTreeMap<String, Entry> = BTreeMap::new();
    match t {
        Ok((versions, medias)) => {
            for m in medias {
                let mid = m.mid5();
                let v = versions.get(&mid).copied().unwrap_or(0);
                map.insert(
                    mid.clone(),
                    Entry {
                        mid,
                        title: m.title.clone(),
                        publisher: m.publisher.name.clone(),
                        kind: m.media_type.clone().unwrap_or_default(),
                        tessloff: Some((m, v)),
                        kondoo: None,
                    },
                );
            }
        }
        Err(e) => eprintln!("warning: Tessloff server unavailable: {e:#}"),
    }
    match k {
        Ok(Some(items)) => {
            for it in items {
                let e = map.entry(it.mid.clone()).or_insert_with(|| Entry {
                    mid: it.mid.clone(),
                    title: it.title.clone(),
                    publisher: "Kondoo Kinderbuchverlag".into(),
                    kind: "Buch".into(),
                    ..Default::default()
                });
                e.kondoo = Some(it);
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("warning: Kondoo page unavailable: {e:#}"),
    }
    Ok(map.into_values().collect())
}

pub fn matches(e: &Entry, q: &str) -> bool {
    let q = q.to_lowercase();
    e.mid.contains(&q)
        || e.title.to_lowercase().contains(&q)
        || e.publisher.to_lowercase().contains(&q)
        || e.kondoo
            .as_ref()
            .map(|k| k.title.to_lowercase().contains(&q))
            .unwrap_or(false)
        || e.tessloff
            .as_ref()
            .and_then(|(m, _)| m.isbn.as_ref())
            .map(|i| i.contains(&q))
            .unwrap_or(false)
}
