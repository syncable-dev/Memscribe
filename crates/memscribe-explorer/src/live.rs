//! The store as it is now: re-read whenever a writer (`memscribe watch`)
//! appends, so the explorer stays current without a restart.

use crate::catalog::Catalog;
use crate::store::{CaptureStore, StoreError, StoreFingerprint, StoreFormat};
use serde::Serialize;
use std::sync::{Arc, Mutex, PoisonError};
use time::OffsetDateTime;

/// What the explorer is reading and how fresh it is.
#[derive(Clone, Debug, Serialize)]
pub struct StoreInfo {
    pub path: String,
    pub format: StoreFormat,
    pub nodes: usize,
    pub unreadable: usize,
    #[serde(with = "time::serde::rfc3339")]
    pub loaded_at: OffsetDateTime,
    /// Goes up by one every time the store is re-read.
    pub version: u64,
}

/// One consistent reading of the store.
#[derive(Debug)]
pub struct Snapshot {
    pub catalog: Catalog,
    pub info: StoreInfo,
}

/// A store, re-read on change.
#[derive(Debug)]
pub struct LiveStore {
    store: CaptureStore,
    current: Mutex<Reading>,
}

#[derive(Debug)]
struct Reading {
    fingerprint: StoreFingerprint,
    snapshot: Arc<Snapshot>,
}

impl LiveStore {
    /// Read the store for the first time.
    ///
    /// # Errors
    /// A [`StoreError`] when the store cannot be read at all.
    pub fn open(store: CaptureStore) -> Result<LiveStore, StoreError> {
        let fingerprint = store.fingerprint();
        let snapshot = Arc::new(read_snapshot(&store, 1)?);
        Ok(LiveStore {
            store,
            current: Mutex::new(Reading {
                fingerprint,
                snapshot,
            }),
        })
    }

    /// The latest reading, re-reading first if the store changed. A store that
    /// cannot be read right now (a writer mid-flight, a file moved away) keeps
    /// serving the last good reading.
    pub fn latest(&self) -> Arc<Snapshot> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let fingerprint = self.store.fingerprint();
        if fingerprint != current.fingerprint {
            current.fingerprint = fingerprint;
            let next_version = current.snapshot.info.version + 1;
            if let Ok(snapshot) = read_snapshot(&self.store, next_version) {
                current.snapshot = Arc::new(snapshot);
            }
        }
        Arc::clone(&current.snapshot)
    }
}

fn read_snapshot(store: &CaptureStore, version: u64) -> Result<Snapshot, StoreError> {
    let contents = store.load()?;
    let info = StoreInfo {
        path: store.path().display().to_string(),
        format: store.format(),
        nodes: contents.nodes.len(),
        unreadable: contents.unreadable,
        loaded_at: OffsetDateTime::now_utc(),
        version,
    };
    Ok(Snapshot {
        catalog: Catalog::build(contents.nodes),
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use memscribe_core::{CodeEpisode, Diff, PreparedNode};
    use std::io::Write;

    fn episode_line(id: &str) -> String {
        let node = PreparedNode::Episode(CodeEpisode {
            path: "src/lib.rs".into(),
            diff: Diff::for_path("src/lib.rs"),
            git: None,
            episode_id: id.into(),
            narration: None,
        });
        format!("{}\n", serde_json::to_string(&node).unwrap())
    }

    fn live_store_with(dir: &tempfile::TempDir, ids: &[&str]) -> (LiveStore, std::path::PathBuf) {
        let path = dir.path().join("nodes.ndjson");
        std::fs::write(
            &path,
            ids.iter().map(|id| episode_line(id)).collect::<String>(),
        )
        .unwrap();
        (
            LiveStore::open(CaptureStore::open(&path).unwrap()).unwrap(),
            path,
        )
    }

    #[test]
    fn an_append_is_picked_up_as_a_new_version() {
        let dir = tempfile::tempdir().unwrap();
        let (live, path) = live_store_with(&dir, &["ep-1"]);
        assert_eq!(live.latest().info.version, 1);

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(episode_line("ep-2").as_bytes()).unwrap();

        let latest = live.latest();
        assert_eq!(latest.info.version, 2);
        assert_eq!(latest.catalog.episodes().len(), 2);
    }

    #[test]
    fn an_unchanged_store_is_not_re_read() {
        let dir = tempfile::tempdir().unwrap();
        let (live, _) = live_store_with(&dir, &["ep-1"]);

        assert!(Arc::ptr_eq(&live.latest(), &live.latest()));
    }

    #[test]
    fn a_store_that_vanishes_keeps_serving_the_last_reading() {
        let dir = tempfile::tempdir().unwrap();
        let (live, path) = live_store_with(&dir, &["ep-1"]);

        std::fs::remove_file(&path).unwrap();

        assert_eq!(live.latest().catalog.episodes().len(), 1);
    }
}
