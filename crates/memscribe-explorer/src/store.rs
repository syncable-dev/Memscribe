//! The capture store the explorer reads: the SQLite database
//! `memscribe watch --sink sqlite` writes, or an NDJSON file of prepared nodes
//! (`--sink ndjson`, `parse`, `git`). Opened read-only, always.

use memscribe_core::PreparedNode;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How a store is laid out on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreFormat {
    /// The SQLite sink's `nodes` table.
    Sqlite,
    /// One prepared node per line.
    Ndjson,
}

/// Why a store could not be read.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Nothing exists at the path.
    #[error("no capture store at {0}")]
    Missing(PathBuf),
    /// The file is not one Memscribe wrote.
    #[error("{path} is not a Memscribe capture store: {reason}")]
    NotAStore {
        /// The offending file.
        path: PathBuf,
        /// What gave it away.
        reason: String,
    },
    /// Reading the file failed.
    #[error("reading {path}: {reason}")]
    Unreadable {
        /// The offending file.
        path: PathBuf,
        /// The underlying failure.
        reason: String,
    },
}

/// Everything a store holds right now.
#[derive(Debug, Default)]
pub struct StoreContents {
    /// The prepared nodes, in the order they were written.
    pub nodes: Vec<PreparedNode>,
    /// Lines or rows that did not parse as a prepared node.
    pub unreadable: usize,
}

/// A cheap stamp of a store's files; it changes whenever a writer appends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreFingerprint(Vec<Option<(SystemTime, u64)>>);

/// A capture store on disk.
#[derive(Clone, Debug)]
pub struct CaptureStore {
    path: PathBuf,
    format: StoreFormat,
}

impl CaptureStore {
    /// Locate a store and tell its format from its first bytes.
    ///
    /// # Errors
    /// [`StoreError::Missing`] when nothing is at `path`.
    pub fn open(path: impl Into<PathBuf>) -> Result<CaptureStore, StoreError> {
        let path = path.into();
        if !path.is_file() {
            return Err(StoreError::Missing(path));
        }
        let format = if starts_with_sqlite_header(&path) {
            StoreFormat::Sqlite
        } else {
            StoreFormat::Ndjson
        };
        Ok(CaptureStore { path, format })
    }

    /// Where the store lives.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// How the store is laid out.
    #[must_use]
    pub fn format(&self) -> StoreFormat {
        self.format
    }

    /// Read every node the store holds.
    ///
    /// # Errors
    /// A [`StoreError`] when the file cannot be read or is not a capture store.
    pub fn load(&self) -> Result<StoreContents, StoreError> {
        match self.format {
            StoreFormat::Sqlite => self.load_sqlite(),
            StoreFormat::Ndjson => self.load_ndjson(),
        }
    }

    /// Stamp the store's files as they are now.
    #[must_use]
    pub fn fingerprint(&self) -> StoreFingerprint {
        let stamps = self.files().iter().map(|f| file_stamp(f)).collect();
        StoreFingerprint(stamps)
    }

    /// The store file plus, for SQLite, the journals a live writer keeps beside it.
    fn files(&self) -> Vec<PathBuf> {
        let mut files = vec![self.path.clone()];
        if self.format == StoreFormat::Sqlite {
            files.extend(
                SQLITE_SIDE_FILES
                    .iter()
                    .map(|suffix| self.side_file(suffix)),
            );
        }
        files
    }

    fn side_file(&self, suffix: &str) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    }

    fn load_ndjson(&self) -> Result<StoreContents, StoreError> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| self.unreadable(e))?;
        let lines = text.lines().filter(|line| !line.trim().is_empty());
        Ok(parse_nodes(lines))
    }

    fn load_sqlite(&self) -> Result<StoreContents, StoreError> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| self.unreadable(e))?;
        db.busy_timeout(WRITER_PATIENCE)
            .map_err(|e| self.unreadable(e))?;
        if !has_nodes_table(&db).map_err(|e| self.unreadable(e))? {
            return Err(StoreError::NotAStore {
                path: self.path.clone(),
                reason: "it has no `nodes` table".into(),
            });
        }
        let mut rows = db
            .prepare("SELECT json FROM nodes ORDER BY rowid")
            .map_err(|e| self.unreadable(e))?;
        let json: Vec<String> = rows
            .query_map([], |row| row.get(0))
            .map_err(|e| self.unreadable(e))?
            .filter_map(Result::ok)
            .collect();
        Ok(parse_nodes(json.iter().map(String::as_str)))
    }

    fn unreadable(&self, reason: impl std::fmt::Display) -> StoreError {
        StoreError::Unreadable {
            path: self.path.clone(),
            reason: reason.to_string(),
        }
    }
}

/// Every SQLite database file opens with these 16 bytes.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";
/// The rollback journal and write-ahead log a writing SQLite keeps beside the db.
const SQLITE_SIDE_FILES: [&str; 2] = ["-journal", "-wal"];
/// How long a read waits on `memscribe watch` holding the write lock.
const WRITER_PATIENCE: Duration = Duration::from_secs(2);

fn starts_with_sqlite_header(path: &Path) -> bool {
    let mut header = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok_and(|()| &header == SQLITE_HEADER)
}

fn has_nodes_table(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'nodes'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
}

fn parse_nodes<'a>(lines: impl Iterator<Item = &'a str>) -> StoreContents {
    let mut contents = StoreContents::default();
    for line in lines {
        match serde_json::from_str(line) {
            Ok(node) => contents.nodes.push(node),
            Err(_) => contents.unreadable += 1,
        }
    }
    contents
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use memscribe_core::{CodeEpisode, Diff, Sink};
    use memscribe_sink::SqliteSink;
    use std::io::Write;

    fn episode(id: &str) -> PreparedNode {
        PreparedNode::Episode(CodeEpisode {
            path: "src/lib.rs".into(),
            diff: Diff::for_path("src/lib.rs"),
            git: None,
            episode_id: id.into(),
            narration: None,
        })
    }

    fn ndjson_line(node: &PreparedNode) -> String {
        serde_json::to_string(node).unwrap()
    }

    #[test]
    fn reads_an_ndjson_store_and_counts_the_lines_it_could_not_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nodes.ndjson");
        let body = format!(
            "{}\n\nnot json\n{}\n",
            ndjson_line(&episode("ep-1")),
            ndjson_line(&episode("ep-2"))
        );
        std::fs::write(&path, body).unwrap();

        let store = CaptureStore::open(&path).unwrap();
        let contents = store.load().unwrap();

        assert_eq!(store.format(), StoreFormat::Ndjson);
        assert_eq!(contents.nodes, vec![episode("ep-1"), episode("ep-2")]);
        assert_eq!(contents.unreadable, 1);
    }

    #[test]
    fn reads_back_what_the_sqlite_sink_wrote_in_write_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.db");
        let mut sink = SqliteSink::open(&path).unwrap();
        for id in ["ep-2", "ep-1"] {
            sink.emit(&episode(id)).unwrap();
        }
        sink.flush().unwrap();
        drop(sink);

        let store = CaptureStore::open(&path).unwrap();

        assert_eq!(store.format(), StoreFormat::Sqlite);
        assert_eq!(
            store.load().unwrap().nodes,
            vec![episode("ep-2"), episode("ep-1")]
        );
    }

    #[test]
    fn refuses_a_path_with_nothing_there() {
        let dir = tempfile::tempdir().unwrap();

        let opened = CaptureStore::open(dir.path().join("absent.db"));

        assert!(matches!(opened, Err(StoreError::Missing(_))));
    }

    #[test]
    fn refuses_a_sqlite_database_with_no_nodes_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .unwrap();

        let loaded = CaptureStore::open(&path).unwrap().load();

        assert!(matches!(loaded, Err(StoreError::NotAStore { .. })));
    }

    #[test]
    fn the_fingerprint_changes_when_a_writer_appends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nodes.ndjson");
        std::fs::write(&path, format!("{}\n", ndjson_line(&episode("ep-1")))).unwrap();
        let store = CaptureStore::open(&path).unwrap();
        let before = store.fingerprint();

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(file, "{}", ndjson_line(&episode("ep-2"))).unwrap();

        assert_ne!(store.fingerprint(), before);
        assert_eq!(store.fingerprint(), store.fingerprint());
    }
}
