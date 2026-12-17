//! On-disk canvas history: one SQLite database per agent.
//!
//! A canvas id names its owning agent: `<alias>` is the agent's own canvas,
//! `<alias>:<name>` another canvas of it ([`canvas_owner`]). Every frame of
//! a canvas whose owner has an [`ArchiveTarget`] is appended to that agent's
//! database by one writer thread, so a render never waits on the disk and
//! never holds the canvas store lock across I/O. Only the authored source is
//! kept: images stay references and are inlined again when a frame is shown.
//!
//! Each agent keeps at most `max_frames` frames and [`MAX_ARCHIVE_BYTES`] of
//! source across all of its canvases; the oldest frames go first, a canvas
//! whose last frame goes is removed, and freed pages are returned to the file
//! system with `incremental_vacuum`.

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// Bytes of authored source each agent keeps, across all of its canvases.
pub const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Schema version stored in `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 1;

/// Free pages (4 KiB each) past which a write returns them to the file system.
const VACUUM_THRESHOLD_PAGES: i64 = 1024;

/// Characters of source kept as a frame's list preview.
const PREVIEW_CHARS: usize = 80;

/// How long a reader waits for queued writes to land.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(10);

fn warn(message: &str) {
    ::zeroclaw_log::record!(
        WARN,
        ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Fail)
            .with_outcome(::zeroclaw_log::EventOutcome::Failure),
        message
    );
}

/// The agent that owns `canvas_id`: the part before the first `:`, or the
/// whole id.
pub fn canvas_owner(canvas_id: &str) -> &str {
    canvas_id
        .split_once(':')
        .map_or(canvas_id, |(owner, _)| owner)
}

/// Where one agent's history lives and how many frames it keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveTarget {
    pub db_path: PathBuf,
    pub max_frames: usize,
}

/// Maps canvas owners to their databases; read at each use, so a config
/// change applies from the next write.
pub trait ArchiveResolver: Send + Sync {
    /// The archive of `owner`, or `None` when its canvases are not kept.
    fn target(&self, owner: &str) -> Option<ArchiveTarget>;
    /// Every owner that may have an archive.
    fn owners(&self) -> Vec<String>;
}

/// A frame as the history list shows it, without its source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FrameMeta {
    pub frame_id: String,
    pub content_type: String,
    pub timestamp: String,
    /// Bytes of authored source.
    pub bytes: usize,
    /// The start of the source, whitespace collapsed.
    pub preview: String,
}

/// A frame as stored: its authored source, images not inlined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFrame {
    pub frame_id: String,
    pub content_type: String,
    pub timestamp: String,
    pub source: String,
}

/// A stored canvas and its latest frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCanvas {
    pub canvas_id: String,
    pub title: Option<String>,
    pub latest: FrameMeta,
}

/// The list preview of `source`.
pub fn preview(source: &str) -> String {
    let mut out = String::new();
    for word in source.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= PREVIEW_CHARS {
            break;
        }
    }
    match out.char_indices().nth(PREVIEW_CHARS) {
        Some((cut, _)) => out[..cut].to_string(),
        None => out,
    }
}

enum Op {
    Append {
        owner: String,
        canvas_id: String,
        frame: StoredFrame,
    },
    Title {
        owner: String,
        canvas_id: String,
        title: Option<String>,
    },
    Clear {
        owner: String,
        canvas_id: String,
    },
    Remove {
        owner: String,
        canvas_id: String,
        frame_id: String,
    },
    Flush(mpsc::Sender<()>),
}

/// Per-agent canvas history databases with one background writer.
pub struct CanvasArchive {
    resolver: Arc<dyn ArchiveResolver>,
    tx: Mutex<mpsc::Sender<Op>>,
    readers: Mutex<HashMap<PathBuf, Connection>>,
}

impl CanvasArchive {
    /// Start the writer thread. Returns `None` when the thread cannot start.
    pub fn start(resolver: Arc<dyn ArchiveResolver>) -> Option<Arc<Self>> {
        let (tx, rx) = mpsc::channel();
        let writer_resolver = resolver.clone();
        std::thread::Builder::new()
            .name("canvas-archive".into())
            .spawn(move || run_writer(writer_resolver.as_ref(), &rx))
            .map_err(|e| warn(&format!("canvas history: writer thread did not start: {e}")))
            .ok()?;
        Some(Arc::new(Self {
            resolver,
            tx: Mutex::new(tx),
            readers: Mutex::new(HashMap::new()),
        }))
    }

    /// The archive of the owner of `canvas_id`, if its canvases are kept.
    pub fn target_for(&self, canvas_id: &str) -> Option<ArchiveTarget> {
        self.resolver.target(canvas_owner(canvas_id))
    }

    /// Every owner that may have an archive.
    pub fn owners(&self) -> Vec<String> {
        self.resolver.owners()
    }

    fn send(&self, op: Op) {
        if self.tx.lock().send(op).is_err() {
            warn("canvas history: writer thread is gone; frame not kept");
        }
    }

    /// Queue `frame` for the history of `canvas_id`.
    pub fn append(&self, canvas_id: &str, frame: StoredFrame) {
        self.send(Op::Append {
            owner: canvas_owner(canvas_id).to_string(),
            canvas_id: canvas_id.to_string(),
            frame,
        });
    }

    /// Queue a title change of `canvas_id`.
    pub fn set_title(&self, canvas_id: &str, title: Option<String>) {
        self.send(Op::Title {
            owner: canvas_owner(canvas_id).to_string(),
            canvas_id: canvas_id.to_string(),
            title,
        });
    }

    /// Queue the removal of `canvas_id` and all of its frames.
    pub fn clear(&self, canvas_id: &str) {
        self.send(Op::Clear {
            owner: canvas_owner(canvas_id).to_string(),
            canvas_id: canvas_id.to_string(),
        });
    }

    /// Queue the removal of one frame of `canvas_id`; the canvas goes too
    /// when it was its last frame.
    pub fn remove_frame(&self, canvas_id: &str, frame_id: &str) {
        self.send(Op::Remove {
            owner: canvas_owner(canvas_id).to_string(),
            canvas_id: canvas_id.to_string(),
            frame_id: frame_id.to_string(),
        });
    }

    /// Block until every write queued before this call has landed (or
    /// [`FLUSH_TIMEOUT`] passes). Call it from a blocking context.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.send(Op::Flush(ack_tx));
        let _ = ack_rx.recv_timeout(FLUSH_TIMEOUT);
    }

    /// Run `read` on the database of `owner`; empty when it has none or the
    /// read fails. Blocking.
    fn read<T: Default>(
        &self,
        owner: &str,
        read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> T {
        let Some(target) = self.resolver.target(owner) else {
            return T::default();
        };
        if !target.db_path.exists() {
            return T::default();
        }
        let mut readers = self.readers.lock();
        if !readers.contains_key(&target.db_path) {
            match open_reader(&target.db_path) {
                Ok(conn) => {
                    readers.insert(target.db_path.clone(), conn);
                }
                Err(e) => {
                    warn(&format!(
                        "canvas history: cannot read {}: {e}",
                        target.db_path.display()
                    ));
                    return T::default();
                }
            }
        }
        let conn = &readers[&target.db_path];
        match read(conn) {
            Ok(value) => value,
            Err(e) => {
                warn(&format!(
                    "canvas history: read of {} failed: {e}",
                    target.db_path.display()
                ));
                // The writer may have rebuilt the file; open it afresh next time.
                readers.remove(&target.db_path);
                T::default()
            }
        }
    }

    /// The newest frame of `canvas_id` and the canvas title. Blocking.
    pub fn latest(&self, canvas_id: &str) -> Option<(StoredFrame, Option<String>)> {
        self.read(canvas_owner(canvas_id), |conn| {
            conn.query_row(
                "SELECT f.frame_id, f.content_type, f.timestamp, f.source, c.title
                 FROM frames f LEFT JOIN canvases c ON c.canvas_id = f.canvas_id
                 WHERE f.canvas_id = ?1 ORDER BY f.seq DESC LIMIT 1",
                params![canvas_id],
                |row| {
                    Ok((
                        StoredFrame {
                            frame_id: row.get(0)?,
                            content_type: row.get(1)?,
                            timestamp: row.get(2)?,
                            source: row.get(3)?,
                        },
                        row.get(4)?,
                    ))
                },
            )
            .optional()
        })
    }

    /// One frame of `canvas_id`. Blocking.
    pub fn frame(&self, canvas_id: &str, frame_id: &str) -> Option<StoredFrame> {
        self.read(canvas_owner(canvas_id), |conn| {
            conn.query_row(
                "SELECT frame_id, content_type, timestamp, source FROM frames
                 WHERE canvas_id = ?1 AND frame_id = ?2",
                params![canvas_id, frame_id],
                |row| {
                    Ok(StoredFrame {
                        frame_id: row.get(0)?,
                        content_type: row.get(1)?,
                        timestamp: row.get(2)?,
                        source: row.get(3)?,
                    })
                },
            )
            .optional()
        })
    }

    /// The history of `canvas_id`, oldest first, without sources. Blocking.
    pub fn history(&self, canvas_id: &str) -> Vec<FrameMeta> {
        self.read(canvas_owner(canvas_id), |conn| {
            let mut stmt = conn.prepare(
                "SELECT frame_id, content_type, timestamp, bytes, preview FROM frames
                 WHERE canvas_id = ?1 ORDER BY seq",
            )?;
            stmt.query_map(params![canvas_id], meta_from_row)?.collect()
        })
    }

    /// The canvases of `owner` with their latest frame. Blocking.
    pub fn canvases(&self, owner: &str) -> Vec<StoredCanvas> {
        self.read(owner, |conn| {
            let mut stmt = conn.prepare(
                "SELECT c.canvas_id, c.title, f.frame_id, f.content_type, f.timestamp,
                        f.bytes, f.preview
                 FROM canvases c JOIN frames f ON f.seq =
                     (SELECT MAX(seq) FROM frames WHERE canvas_id = c.canvas_id)
                 ORDER BY c.canvas_id",
            )?;
            stmt.query_map([], |row| {
                Ok(StoredCanvas {
                    canvas_id: row.get(0)?,
                    title: row.get(1)?,
                    latest: FrameMeta {
                        frame_id: row.get(2)?,
                        content_type: row.get(3)?,
                        timestamp: row.get(4)?,
                        bytes: row.get::<_, i64>(5)?.max(0) as usize,
                        preview: row.get(6)?,
                    },
                })
            })?
            .collect()
        })
    }
}

fn meta_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FrameMeta> {
    Ok(FrameMeta {
        frame_id: row.get(0)?,
        content_type: row.get(1)?,
        timestamp: row.get(2)?,
        bytes: row.get::<_, i64>(3)?.max(0) as usize,
        preview: row.get(4)?,
    })
}

fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

/// Open (creating when new) the database at `path`. A file that is not a
/// usable canvas database is moved aside and replaced by an empty one.
fn open_writer(path: &Path) -> Result<Connection, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    match init_db(path) {
        Ok(conn) => Ok(conn),
        Err(first) => {
            let backup = path.with_extension(format!(
                "db.broken-{}",
                chrono::Utc::now().format("%Y%m%d%H%M%S")
            ));
            warn(&format!(
                "canvas history: {} is unusable ({first}); moving it to {} and starting empty",
                path.display(),
                backup.display()
            ));
            std::fs::rename(path, &backup).map_err(|e| format!("move aside: {e}"))?;
            for suffix in ["-wal", "-shm"] {
                let mut side = path.as_os_str().to_owned();
                side.push(suffix);
                let _ = std::fs::remove_file(PathBuf::from(side));
            }
            init_db(path).map_err(|e| e.to_string())
        }
    }
}

fn init_db(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    match version {
        0 => {
            // auto_vacuum takes effect only before the first table exists.
            conn.execute_batch(
                "PRAGMA auto_vacuum = INCREMENTAL;
                 PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 CREATE TABLE IF NOT EXISTS canvases (
                     canvas_id  TEXT PRIMARY KEY,
                     title      TEXT,
                     updated_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS frames (
                     seq          INTEGER PRIMARY KEY AUTOINCREMENT,
                     canvas_id    TEXT NOT NULL,
                     frame_id     TEXT NOT NULL UNIQUE,
                     content_type TEXT NOT NULL,
                     timestamp    TEXT NOT NULL,
                     bytes        INTEGER NOT NULL,
                     preview      TEXT NOT NULL,
                     source       TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS frames_by_canvas ON frames (canvas_id, seq);
                 PRAGMA user_version = 1;",
            )
            .map_err(|e| e.to_string())?;
        }
        SCHEMA_VERSION => {
            conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
                .map_err(|e| e.to_string())?;
        }
        other => return Err(format!("unknown schema version {other}")),
    }
    // Touch both tables so a damaged file fails here, not on the first write.
    conn.query_row(
        "SELECT (SELECT COUNT(*) FROM canvases) + (SELECT COUNT(*) FROM frames)",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map_err(|e| e.to_string())?;
    Ok(conn)
}

fn run_writer(resolver: &dyn ArchiveResolver, rx: &mpsc::Receiver<Op>) {
    let mut conns: HashMap<PathBuf, Connection> = HashMap::new();
    while let Ok(op) = rx.recv() {
        let (owner, canvas_id) = match &op {
            Op::Flush(ack) => {
                let _ = ack.send(());
                continue;
            }
            Op::Append {
                owner, canvas_id, ..
            }
            | Op::Title {
                owner, canvas_id, ..
            }
            | Op::Clear { owner, canvas_id }
            | Op::Remove {
                owner, canvas_id, ..
            } => (owner.clone(), canvas_id.clone()),
        };
        let Some(target) = resolver.target(&owner) else {
            continue;
        };
        if !conns.contains_key(&target.db_path) {
            match open_writer(&target.db_path) {
                Ok(conn) => {
                    conns.insert(target.db_path.clone(), conn);
                }
                Err(e) => {
                    warn(&format!(
                        "canvas history: cannot open {}: {e}",
                        target.db_path.display()
                    ));
                    continue;
                }
            }
        }
        let conn = conns
            .get_mut(&target.db_path)
            .expect("connection was just opened");
        let result = match op {
            Op::Append { frame, .. } => append(conn, &target, &canvas_id, &frame),
            Op::Title { title, .. } => conn
                .execute(
                    "UPDATE canvases SET title = ?2 WHERE canvas_id = ?1",
                    params![canvas_id, title],
                )
                .map(|_| ()),
            Op::Clear { .. } => clear(conn, &canvas_id),
            Op::Remove { frame_id, .. } => remove_frame(conn, &canvas_id, &frame_id),
            Op::Flush(_) => Ok(()),
        };
        if let Err(e) = result {
            warn(&format!(
                "canvas history: write to {} failed: {e}",
                target.db_path.display()
            ));
            // Reopen next time; a rebuilt or replaced file gets a fresh handle.
            conns.remove(&target.db_path);
        }
    }
}

fn append(
    conn: &mut Connection,
    target: &ArchiveTarget,
    canvas_id: &str,
    frame: &StoredFrame,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO canvases (canvas_id, title, updated_at) VALUES (?1, NULL, ?2)
         ON CONFLICT(canvas_id) DO UPDATE SET updated_at = excluded.updated_at",
        params![canvas_id, frame.timestamp],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO frames
             (canvas_id, frame_id, content_type, timestamp, bytes, preview, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            canvas_id,
            frame.frame_id,
            frame.content_type,
            frame.timestamp,
            frame.source.len() as i64,
            preview(&frame.source),
            frame.source
        ],
    )?;
    trim(&tx, target.max_frames)?;
    tx.commit()?;
    reclaim(conn)
}

/// Drop the oldest frames past `max_frames` or [`MAX_ARCHIVE_BYTES`] (the
/// newest frame always stays), then canvases left without frames.
fn trim(tx: &rusqlite::Transaction<'_>, max_frames: usize) -> rusqlite::Result<()> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM frames", [], |row| row.get(0))?;
    let excess = count - max_frames.max(1) as i64;
    if excess > 0 {
        tx.execute(
            "DELETE FROM frames WHERE seq IN (SELECT seq FROM frames ORDER BY seq LIMIT ?1)",
            params![excess],
        )?;
    }
    let mut total: i64 = tx.query_row("SELECT COALESCE(SUM(bytes), 0) FROM frames", [], |row| {
        row.get(0)
    })?;
    let mut remaining = count.min(max_frames.max(1) as i64);
    while total > MAX_ARCHIVE_BYTES as i64 && remaining > 1 {
        let Some((seq, bytes)) = tx
            .query_row(
                "SELECT seq, bytes FROM frames ORDER BY seq LIMIT 1",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
        else {
            break;
        };
        tx.execute("DELETE FROM frames WHERE seq = ?1", params![seq])?;
        total -= bytes;
        remaining -= 1;
    }
    tx.execute(
        "DELETE FROM canvases WHERE canvas_id NOT IN (SELECT canvas_id FROM frames)",
        [],
    )?;
    Ok(())
}

fn clear(conn: &mut Connection, canvas_id: &str) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM frames WHERE canvas_id = ?1",
        params![canvas_id],
    )?;
    tx.execute(
        "DELETE FROM canvases WHERE canvas_id = ?1",
        params![canvas_id],
    )?;
    tx.commit()?;
    reclaim(conn)
}

fn remove_frame(conn: &mut Connection, canvas_id: &str, frame_id: &str) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM frames WHERE canvas_id = ?1 AND frame_id = ?2",
        params![canvas_id, frame_id],
    )?;
    tx.execute(
        "DELETE FROM canvases WHERE canvas_id = ?1 \
         AND NOT EXISTS (SELECT 1 FROM frames WHERE canvas_id = ?1)",
        params![canvas_id],
    )?;
    tx.commit()?;
    reclaim(conn)
}

/// Give free pages back to the file system once enough have built up.
fn reclaim(conn: &Connection) -> rusqlite::Result<()> {
    let free: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    if free < VACUUM_THRESHOLD_PAGES {
        return Ok(());
    }
    // Each step of the statement frees pages; run it to the end.
    let mut stmt = conn.prepare("PRAGMA incremental_vacuum")?;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() {}
    drop(rows);
    drop(stmt);
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed {
        dir: PathBuf,
        max_frames: usize,
    }

    impl ArchiveResolver for Fixed {
        fn target(&self, owner: &str) -> Option<ArchiveTarget> {
            (owner != "nobody").then(|| ArchiveTarget {
                db_path: self.dir.join(owner).join("canvas.db"),
                max_frames: self.max_frames,
            })
        }
        fn owners(&self) -> Vec<String> {
            vec!["a".into(), "b".into()]
        }
    }

    fn archive(dir: &Path, max_frames: usize) -> Arc<CanvasArchive> {
        CanvasArchive::start(Arc::new(Fixed {
            dir: dir.to_path_buf(),
            max_frames,
        }))
        .unwrap()
    }

    fn stored(id: &str, source: &str) -> StoredFrame {
        StoredFrame {
            frame_id: id.into(),
            content_type: "html".into(),
            timestamp: "2026-12-16T13:42:52Z".into(),
            source: source.into(),
        }
    }

    #[test]
    fn owner_is_the_part_before_the_first_colon() {
        assert_eq!(canvas_owner("zero"), "zero");
        assert_eq!(canvas_owner("zero:notes"), "zero");
        assert_eq!(canvas_owner("zero:a:b"), "zero");
    }

    #[test]
    fn preview_collapses_whitespace_and_caps_length() {
        assert_eq!(preview("<p>\n  hi   there</p>"), "<p> hi there</p>");
        assert_eq!(preview(&"x".repeat(500)).chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn frames_round_trip_and_agents_stay_apart() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 100);
        archive.append("a", stored("f1", "<p>one</p>"));
        archive.append("a:notes", stored("f2", "<p>two</p>"));
        archive.append("b", stored("f3", "<p>three</p>"));
        archive.set_title("a:notes", Some("Notes".into()));
        archive.flush();

        let (latest, title) = archive.latest("a:notes").unwrap();
        assert_eq!(latest.source, "<p>two</p>");
        assert_eq!(title.as_deref(), Some("Notes"));
        assert_eq!(archive.frame("a", "f1").unwrap().source, "<p>one</p>");
        // Another agent's frame is not found through this canvas.
        assert!(archive.frame("a", "f3").is_none());
        let ids: Vec<String> = archive
            .canvases("a")
            .into_iter()
            .map(|c| c.canvas_id)
            .collect();
        assert_eq!(ids, ["a", "a:notes"]);
        assert_eq!(archive.canvases("b").len(), 1);
        assert!(dir.path().join("a/canvas.db").exists());
        assert!(dir.path().join("b/canvas.db").exists());
    }

    #[test]
    fn an_owner_without_a_target_keeps_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 100);
        archive.append("nobody", stored("f1", "x"));
        archive.flush();
        assert!(archive.latest("nobody").is_none());
        assert!(!dir.path().join("nobody").exists());
    }

    #[test]
    fn oldest_frames_go_first_across_canvases_and_empty_canvases_go() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 3);
        archive.append("a:old", stored("f1", "1"));
        archive.append("a:old", stored("f2", "2"));
        archive.append("a", stored("f3", "3"));
        archive.append("a", stored("f4", "4"));
        archive.append("a", stored("f5", "5"));
        archive.flush();
        let ids: Vec<String> = archive
            .history("a")
            .into_iter()
            .map(|m| m.frame_id)
            .collect();
        assert_eq!(ids, ["f3", "f4", "f5"]);
        assert!(archive.history("a:old").is_empty());
        assert_eq!(archive.canvases("a").len(), 1);
    }

    #[test]
    fn clear_removes_the_canvas_and_its_frames() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 100);
        archive.append("a", stored("f1", "1"));
        archive.append("a:x", stored("f2", "2"));
        archive.clear("a");
        archive.flush();
        assert!(archive.latest("a").is_none());
        assert!(archive.latest("a:x").is_some());
    }

    #[test]
    fn removing_a_frame_keeps_the_others_and_the_last_takes_the_canvas() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 100);
        archive.append("a", stored("f1", "1"));
        archive.append("a", stored("f2", "2"));
        archive.append("a:x", stored("f3", "3"));
        archive.remove_frame("a", "f2");
        // A frame of another canvas is not touched by its id.
        archive.remove_frame("a", "f3");
        archive.flush();
        assert_eq!(archive.latest("a").unwrap().0.frame_id, "f1");
        assert!(archive.frame("a", "f2").is_none());
        assert!(archive.latest("a:x").is_some());
        archive.remove_frame("a", "f1");
        archive.flush();
        assert!(archive.latest("a").is_none());
        let ids: Vec<String> = archive
            .canvases("a")
            .into_iter()
            .map(|c| c.canvas_id)
            .collect();
        assert_eq!(ids, ["a:x"]);
    }

    #[test]
    fn history_meta_carries_size_and_preview() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 100);
        archive.append("a", stored("f1", "<h1>Title</h1>"));
        archive.flush();
        let meta = &archive.history("a")[0];
        assert_eq!(meta.bytes, 14);
        assert_eq!(meta.preview, "<h1>Title</h1>");
        assert_eq!(meta.content_type, "html");
    }

    #[test]
    fn deleted_frames_give_space_back() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 100);
        let big = "y".repeat(512 * 1024);
        for i in 0..40 {
            archive.append("a", stored(&format!("f{i}"), &big));
        }
        archive.flush();
        let path = dir.path().join("a/canvas.db");
        let full = std::fs::metadata(&path).unwrap().len();
        archive.clear("a");
        archive.flush();
        let after = std::fs::metadata(&path).unwrap().len();
        assert!(
            after < full / 4,
            "file did not shrink: {full} -> {after} bytes"
        );
    }

    #[test]
    fn an_unusable_file_is_moved_aside_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/canvas.db");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"this is not a database at all, not even close....").unwrap();
        let archive = archive(dir.path(), 100);
        archive.append("a", stored("f1", "1"));
        archive.flush();
        assert!(archive.latest("a").is_some());
        let moved = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains("broken"));
        assert!(moved);
    }

    #[test]
    fn a_lower_limit_applies_on_the_next_write() {
        let dir = tempfile::tempdir().unwrap();
        let wide = archive(dir.path(), 100);
        for i in 0..10 {
            wide.append("a", stored(&format!("f{i}"), "x"));
        }
        wide.flush();
        let narrow = archive(dir.path(), 4);
        narrow.append("a", stored("f10", "x"));
        narrow.flush();
        assert_eq!(narrow.history("a").len(), 4);
    }
}
