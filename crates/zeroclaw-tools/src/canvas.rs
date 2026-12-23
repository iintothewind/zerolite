//! Live Canvas (A2UI) tool — push rendered content to a web canvas in real time.
//!
//! Frames (`render`, `update`, `clear`) are the canvas's canonical state: the
//! store keeps the current frame and a bounded history, and every viewer
//! converges on them. Requests that need the user's browser (`eval`,
//! `screenshot`) travel as *control* events instead: they are broadcast to the
//! connected viewers but never touch the frame state, and the first viewer
//! that answers through [`CanvasStore::resolve`] completes the tool call.

use async_trait::async_trait;
use base64::Engine as _;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};
use zeroclaw_api::media::{MarkerKind, RenderedMarker};
use zeroclaw_api::tool::{Tool, ToolOutput, ToolResult};
use zeroclaw_config::policy::SecurityPolicy;

use crate::canvas_archive::{CanvasArchive, FrameMeta, StoredFrame, canvas_owner, preview};
use crate::canvas_images::{ImageInliner, read_permitted_file};
use crate::image_info::ImageInfoTool;
use crate::web_fetch::WebFetchTool;

/// Maximum authored source per canvas frame (10 MB), from `content` or
/// `content_path`. Big enough to inline a script library such as p5.js.
pub const MAX_CONTENT_SIZE: usize = 10 * 1024 * 1024;

/// Most of a frame's source `snapshot` hands back to the model (256 KB); the
/// rest is cut and the total size reported.
pub const MAX_SNAPSHOT_CHARS: usize = 256 * 1024;

/// The first [`MAX_SNAPSHOT_CHARS`] bytes of `source`, cut on a char
/// boundary, and whether anything was cut.
fn snapshot_content(source: &str) -> (&str, bool) {
    if source.len() <= MAX_SNAPSHOT_CHARS {
        return (source, false);
    }
    let mut end = MAX_SNAPSHOT_CHARS;
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    (&source[..end], true)
}

/// Maximum decoded size of a screenshot a viewer may hand back (512 KB).
pub const MAX_SCREENSHOT_BYTES: usize = 512 * 1024;

/// Maximum width or height, in pixels, of a returned screenshot.
pub const MAX_SCREENSHOT_EDGE: u32 = 1600;

/// Maximum characters of an eval result passed back to the agent.
pub const MAX_EVAL_RESULT_CHARS: usize = 32 * 1024;

/// Maximum characters of a viewer-reported error passed back to the agent.
const MAX_ERROR_CHARS: usize = 2000;

/// Maximum number of history frames kept per canvas.
const MAX_HISTORY_FRAMES: usize = 50;

/// Broadcast channel capacity per canvas.
const BROADCAST_CAPACITY: usize = 64;

/// Maximum number of concurrent canvases to prevent memory exhaustion.
const MAX_CANVAS_COUNT: usize = 100;

/// Maximum number of eval/screenshot requests waiting for a viewer at once.
const MAX_PENDING_REQUESTS: usize = 32;

/// Total bytes of history frames kept per canvas; the oldest go first, the
/// current frame always stays. Inlined images make frames large.
const MAX_HISTORY_BYTES: usize = 32 * 1024 * 1024;

/// Default and bounds of `eval`'s `timeout_secs`.
const EVAL_TIMEOUT_DEFAULT_SECS: u64 = 10;
const EVAL_TIMEOUT_MAX_SECS: u64 = 60;

/// Extra time the tool waits beyond the viewer's own eval timeout, so the
/// viewer's precise "timed out" answer arrives before the tool gives up.
const EVAL_ANSWER_MARGIN: Duration = Duration::from_secs(3);

/// How long `screenshot` waits for a viewer's answer.
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long `outline` waits for a viewer's answer.
const OUTLINE_TIMEOUT: Duration = Duration::from_secs(20);

/// Canvas id used when neither the call nor the tool names one.
const FALLBACK_CANVAS_ID: &str = "default";

/// Allowed content types for canvas frames via the REST API.
pub const ALLOWED_CONTENT_TYPES: &[&str] = &["html", "svg", "markdown", "text"];

/// Actions the canvas tool accepts.
const ACTIONS: &[&str] = &[
    "render",
    "update",
    "snapshot",
    "load_frame",
    "list",
    "clear",
    "eval",
    "screenshot",
    "outline",
];

/// Shortest frame id prefix `load_frame` accepts.
const MIN_FRAME_PREFIX: usize = 4;

/// A single canvas frame (one render).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasFrame {
    /// Unique frame identifier.
    pub frame_id: String,
    /// Content type: `html`, `svg`, `markdown`, or `text`.
    pub content_type: String,
    /// The rendered content.
    pub content: String,
    /// ISO-8601 timestamp of when the frame was created.
    pub timestamp: String,
    /// The source as the agent wrote it, when it differs from `content`
    /// (image references the tool inlined). Server-side only: viewers get
    /// `content`; `snapshot` and `update` work on this.
    #[serde(skip)]
    pub source: Option<String>,
}

impl CanvasFrame {
    /// The source as the agent wrote it.
    pub fn authored(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.content)
    }
}

/// One canvas as `list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasInfo {
    pub canvas_id: String,
    /// Title set by the last `render` that gave one.
    pub title: Option<String>,
    /// Content type of the current frame; `None` when the canvas is empty.
    pub content_type: Option<String>,
    /// Bytes of the authored source of the current frame.
    pub bytes: usize,
    pub frame_id: Option<String>,
    pub updated_at: Option<String>,
    /// Canvas windows currently showing this canvas.
    pub viewers: usize,
}

/// What a control request asks the viewer to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasRequestKind {
    /// Evaluate a JavaScript expression in the live html frame.
    Eval,
    /// Rasterize the live frame and return it as an image.
    Screenshot,
    /// List the live frame's visible elements and their boxes.
    Outline,
}

/// A request broadcast to viewers; never part of the frame history.
#[derive(Debug, Clone, Serialize)]
pub struct CanvasControl {
    /// Correlates the viewer's answer with the waiting tool call.
    pub request_id: String,
    /// What the viewer should do.
    pub kind: CanvasRequestKind,
    /// The expression for `eval`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    /// How long the viewer lets the request run before answering that it
    /// timed out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// For `screenshot`: capture only this area, page CSS px
    /// `[x, y, width, height]` (the numbers a Canvas selection gives).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<[f64; 4]>,
}

/// One item on a canvas's broadcast channel.
#[derive(Debug, Clone)]
pub enum CanvasEvent {
    /// A new frame (including the `clear` signal frame).
    Frame(CanvasFrame),
    /// An eval/screenshot request for connected viewers.
    Control(CanvasControl),
    /// A frame was removed; `current` is the frame the canvas shows now
    /// (`None` when it was the last one).
    Removed {
        frame_id: String,
        current: Option<CanvasFrame>,
    },
}

/// What a whole-frame screenshot covers: the viewer trims the blank page around
/// the drawn content, so the agent needs the box to map the image back to the
/// page. Page CSS px, the same numbers `region` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct CapturedArea {
    /// Captured box, `[x, y, width, height]`.
    pub region: [u32; 4],
    /// The page it was cut from, `[width, height]`.
    pub page: [u32; 2],
}

/// A validated screenshot returned by a viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasImage {
    /// Raw encoded image bytes.
    pub bytes: Vec<u8>,
    /// `jpeg` or `png`.
    pub format: &'static str,
    /// Pixel width read from the image header.
    pub width: u32,
    /// Pixel height read from the image header.
    pub height: u32,
    /// The part of the page it shows, when the viewer chose it.
    pub area: Option<CapturedArea>,
}

/// A viewer's successful answer to a control request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasResponse {
    /// Eval result (JSON-serialized by the viewer) or outline text.
    Text(String),
    /// Screenshot image.
    Image(CanvasImage),
}

/// Why a control request could not be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// No viewer is connected to the canvas.
    NoViewer,
    /// Too many requests are already waiting.
    TooMany,
}

/// Why a viewer's answer was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// No request with this id is waiting on this canvas (unknown, already
    /// answered by another viewer, or timed out).
    NotPending,
    /// The answer is malformed; the request keeps waiting.
    Invalid(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotPending => write!(f, "no pending canvas request with this id"),
            Self::Invalid(reason) => write!(f, "{reason}"),
        }
    }
}

/// One exact-text replacement applied by [`CanvasStore::patch`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CanvasEdit {
    /// Text that must occur exactly once in the current frame source.
    pub old_text: String,
    /// Replacement text.
    pub new_text: String,
}

/// Why a patch was refused; nothing changes when one is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// The canvas has no current frame.
    Empty,
    /// No edits were given.
    NoEdits,
    /// Edit `n` (1-based) has an empty `old_text`.
    EmptyOldText(usize),
    /// Edit `n` (1-based) matched nothing.
    NotFound(usize),
    /// Edit `n` (1-based) matched more than once.
    Ambiguous(usize, usize),
    /// The patched frame would exceed [`MAX_CONTENT_SIZE`].
    TooLarge,
    /// Another frame replaced the one the change was based on.
    Changed,
}

impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "the canvas is empty; use render first"),
            Self::NoEdits => write!(f, "no edits given"),
            Self::EmptyOldText(n) => write!(f, "edit {n}: old_text is empty"),
            Self::NotFound(n) => write!(
                f,
                "edit {n}: old_text was not found in the current frame (take a snapshot to see the exact source)"
            ),
            Self::Ambiguous(n, count) => write!(
                f,
                "edit {n}: old_text matched {count} times; include more surrounding text"
            ),
            Self::TooLarge => write!(
                f,
                "the patched frame exceeds the maximum size of {MAX_CONTENT_SIZE} bytes"
            ),
            Self::Changed => write!(
                f,
                "the canvas changed while this change was being prepared; try again"
            ),
        }
    }
}

/// Per-canvas state: current content + history + broadcast sender.
struct CanvasEntry {
    current: Option<CanvasFrame>,
    history: Vec<CanvasFrame>,
    title: Option<String>,
    tx: broadcast::Sender<CanvasEvent>,
}

impl CanvasEntry {
    fn new() -> Self {
        Self {
            current: None,
            history: Vec::new(),
            title: None,
            tx: broadcast::channel(BROADCAST_CAPACITY).0,
        }
    }

    /// Make `frame` current, record it in the in-memory history unless the
    /// canvas's history is kept on disk, and broadcast it.
    fn push(&mut self, frame: CanvasFrame, keep_history: bool) {
        self.current = Some(frame.clone());
        if !keep_history {
            self.history.clear();
            let _ = self.tx.send(CanvasEvent::Frame(frame));
            return;
        }
        self.history.push(frame.clone());
        if self.history.len() > MAX_HISTORY_FRAMES {
            let excess = self.history.len() - MAX_HISTORY_FRAMES;
            self.history.drain(..excess);
        }
        let frame_bytes =
            |f: &CanvasFrame| f.content.len() + f.source.as_ref().map_or(0, String::len);
        let mut total: usize = self.history.iter().map(frame_bytes).sum();
        while total > MAX_HISTORY_BYTES && self.history.len() > 1 {
            total -= frame_bytes(&self.history.remove(0));
        }
        // Best-effort broadcast — ignore errors (no receivers is fine).
        let _ = self.tx.send(CanvasEvent::Frame(frame));
    }
}

type PendingResult = Result<CanvasResponse, String>;

struct Pending {
    canvas_id: String,
    kind: CanvasRequestKind,
    tx: oneshot::Sender<PendingResult>,
}

type PendingMap = Arc<Mutex<HashMap<String, Pending>>>;

/// A control request waiting for a viewer's answer. Dropping it withdraws the
/// request, so a late answer is refused as not pending.
pub struct PendingRequest {
    request_id: String,
    rx: oneshot::Receiver<PendingResult>,
    pending: PendingMap,
}

impl PendingRequest {
    /// The id viewers answer with.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Wait for the first viewer answer; `None` on timeout.
    pub async fn wait(mut self, timeout: Duration) -> Option<PendingResult> {
        match tokio::time::timeout(timeout, &mut self.rx).await {
            Ok(Ok(result)) => Some(result),
            Ok(Err(_)) | Err(_) => None,
        }
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        self.pending.lock().remove(&self.request_id);
    }
}

fn new_frame(content_type: &str, content: &str) -> CanvasFrame {
    CanvasFrame {
        frame_id: uuid::Uuid::new_v4().to_string(),
        content_type: content_type.to_string(),
        content: content.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        source: None,
    }
}

/// A frame showing `rendered`, remembering `authored` when they differ.
pub fn frame_with_source(content_type: &str, authored: &str, rendered: String) -> CanvasFrame {
    let mut frame = new_frame(content_type, "");
    if rendered != authored {
        frame.source = Some(authored.to_string());
    }
    frame.content = rendered;
    frame
}

/// Apply exact-text edits to `source` in order; all or nothing.
pub fn apply_edits(source: &str, edits: &[CanvasEdit]) -> Result<String, PatchError> {
    if edits.is_empty() {
        return Err(PatchError::NoEdits);
    }
    let mut content = source.to_string();
    for (index, edit) in edits.iter().enumerate() {
        let n = index + 1;
        if edit.old_text.is_empty() {
            return Err(PatchError::EmptyOldText(n));
        }
        match content.matches(edit.old_text.as_str()).count() {
            0 => return Err(PatchError::NotFound(n)),
            1 => content = content.replacen(&edit.old_text, &edit.new_text, 1),
            count => return Err(PatchError::Ambiguous(n, count)),
        }
    }
    if content.len() > MAX_CONTENT_SIZE {
        return Err(PatchError::TooLarge);
    }
    Ok(content)
}

/// Where `render` puts new content relative to the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    Replace,
    Append,
    Prepend,
}

/// Case-insensitive byte offset of the last `needle` (ASCII) in `haystack`.
fn rfind_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    haystack.to_ascii_lowercase().rfind(needle)
}

/// End offset of the first opening `<tag ...>` (ASCII, case-insensitive).
fn after_open_tag(haystack: &str, tag: &str) -> Option<usize> {
    let lower = haystack.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&format!("<{tag}")) {
        let start = from + pos;
        let next = lower.as_bytes().get(start + tag.len() + 1).copied();
        if matches!(next, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            return lower[start..].find('>').map(|end| start + end + 1);
        }
        from = start + 1;
    }
    None
}

/// Combine the current authored source with new content for append/prepend:
/// inside `<body>` for html, inside the root `<svg>` for svg, else on a new line.
pub fn combine_sources(content_type: &str, current: &str, added: &str, mode: RenderMode) -> String {
    let container = match content_type {
        "html" => Some("body"),
        "svg" => Some("svg"),
        _ => None,
    };
    let joined = |a: &str, b: &str| {
        if a.is_empty() || b.is_empty() || a.ends_with('\n') {
            format!("{a}{b}")
        } else {
            format!("{a}\n{b}")
        }
    };
    match mode {
        RenderMode::Replace => added.to_string(),
        RenderMode::Append => {
            match container.and_then(|t| rfind_ascii_ci(current, &format!("</{t}"))) {
                Some(at) => format!("{}{added}{}", &current[..at], &current[at..]),
                None => joined(current, added),
            }
        }
        RenderMode::Prepend => match container.and_then(|t| after_open_tag(current, t)) {
            Some(at) => format!("{}{added}{}", &current[..at], &current[at..]),
            None => joined(added, current),
        },
    }
}

/// Truncate `text` to at most `max` characters, marking the cut.
fn truncate_chars(text: String, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}… [truncated]", &text[..cut]),
        None => text,
    }
}

/// Decode and validate a viewer's `data:image/(jpeg|png);base64,...` payload.
pub fn decode_screenshot(payload: &str) -> Result<CanvasImage, String> {
    let (declared, data) = if let Some(rest) = payload.strip_prefix("data:image/jpeg;base64,") {
        ("jpeg", rest)
    } else if let Some(rest) = payload.strip_prefix("data:image/png;base64,") {
        ("png", rest)
    } else {
        return Err("screenshot must be a data:image/jpeg or data:image/png base64 URI".into());
    };
    // Base64 inflates by 4/3; reject an oversized payload before decoding it.
    if data.len() > MAX_SCREENSHOT_BYTES.div_ceil(3) * 4 + 4 {
        return Err(format!(
            "screenshot exceeds the maximum size of {MAX_SCREENSHOT_BYTES} bytes"
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|e| format!("screenshot is not valid base64: {e}"))?;
    if bytes.len() > MAX_SCREENSHOT_BYTES {
        return Err(format!(
            "screenshot exceeds the maximum size of {MAX_SCREENSHOT_BYTES} bytes"
        ));
    }
    let format = ImageInfoTool::detect_format(&bytes);
    if format != declared {
        return Err(format!(
            "screenshot declared as {declared} but its bytes are {format}"
        ));
    }
    let (width, height) = ImageInfoTool::extract_dimensions(&bytes, format)
        .ok_or_else(|| "screenshot dimensions could not be read".to_string())?;
    if width == 0 || height == 0 || width > MAX_SCREENSHOT_EDGE || height > MAX_SCREENSHOT_EDGE {
        return Err(format!(
            "screenshot is {width}x{height}; each side must be 1..={MAX_SCREENSHOT_EDGE} px"
        ));
    }
    Ok(CanvasImage {
        bytes,
        format: if format == "png" { "png" } else { "jpeg" },
        width,
        height,
        area: None,
    })
}

/// Shared canvas store — holds all active canvases.
/// Thread-safe and cheaply cloneable (wraps `Arc`).
///
/// With an archive set ([`Self::set_archive`]), the history of every canvas
/// whose owner has one is kept on disk instead of in memory, and a canvas not
/// in memory is loaded from it on first use ([`Self::ensure_loaded`]).
#[derive(Clone)]
pub struct CanvasStore {
    inner: Arc<RwLock<HashMap<String, CanvasEntry>>>,
    pending: PendingMap,
    archive: Arc<RwLock<Option<Arc<CanvasArchive>>>>,
    /// Each agent's image inliner, used to show its stored frames again.
    inliners: Arc<RwLock<HashMap<String, Arc<ImageInliner>>>>,
}

/// What a canvas shows after [`CanvasStore::remove_frame`].
#[derive(Debug, Clone)]
pub struct RemovedFrame {
    /// The frame now current; `None` when the canvas is empty.
    pub current: Option<CanvasFrame>,
}

/// One frame of a canvas history list: its metadata, not its content.
pub type CanvasFrameMeta = FrameMeta;

fn meta_of(frame: &CanvasFrame) -> FrameMeta {
    FrameMeta {
        frame_id: frame.frame_id.clone(),
        content_type: frame.content_type.clone(),
        timestamp: frame.timestamp.clone(),
        bytes: frame.authored().len(),
        preview: preview(frame.authored()),
    }
}

fn stored_of(frame: &CanvasFrame) -> StoredFrame {
    StoredFrame {
        frame_id: frame.frame_id.clone(),
        content_type: frame.content_type.clone(),
        timestamp: frame.timestamp.clone(),
        source: frame.authored().to_string(),
    }
}

impl Default for CanvasStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CanvasStore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            archive: Arc::new(RwLock::new(None)),
            inliners: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Whether an archive is set.
    pub fn has_archive(&self) -> bool {
        self.archive.read().is_some()
    }

    /// Keep canvas history on disk through `archive` (or stop, with `None`).
    pub fn set_archive(&self, archive: Option<Arc<CanvasArchive>>) {
        *self.archive.write() = archive;
    }

    /// Let stored frames of `owner`'s canvases be shown with its images
    /// inlined again.
    pub fn register_inliner(&self, owner: &str, inliner: Arc<ImageInliner>) {
        self.inliners.write().insert(owner.to_string(), inliner);
    }

    /// The archive that keeps the history of `canvas_id`, if any.
    fn archive_for(&self, canvas_id: &str) -> Option<Arc<CanvasArchive>> {
        let archive = self.archive.read().clone()?;
        archive.target_for(canvas_id).is_some().then_some(archive)
    }

    /// Record a published frame in the archive of its canvas, if any.
    fn archive_frame(&self, canvas_id: &str, frame: &CanvasFrame) {
        if let Some(archive) = self.archive_for(canvas_id) {
            archive.append(canvas_id, stored_of(frame));
        }
    }

    /// `frame` as a viewer gets it: its images inlined by the owner's inliner
    /// when one is registered, else its source as stored.
    async fn rehydrate(&self, canvas_id: &str, stored: StoredFrame) -> CanvasFrame {
        let inliner = self.inliners.read().get(canvas_owner(canvas_id)).cloned();
        let content = match inliner {
            Some(inliner) => {
                inliner
                    .inline(&stored.content_type, &stored.source)
                    .await
                    .content
            }
            None => stored.source.clone(),
        };
        CanvasFrame {
            source: (content != stored.source).then_some(stored.source),
            frame_id: stored.frame_id,
            content_type: stored.content_type,
            content,
            timestamp: stored.timestamp,
        }
    }

    /// Load the latest stored frame of `canvas_id` when the canvas has no
    /// frame in memory (after a restart, or after it was dropped).
    pub async fn ensure_loaded(&self, canvas_id: &str) {
        if self.snapshot(canvas_id).is_some() {
            return;
        }
        let Some(archive) = self.archive_for(canvas_id) else {
            return;
        };
        let id = canvas_id.to_string();
        let loaded = tokio::task::spawn_blocking(move || {
            archive.flush();
            archive.latest(&id)
        })
        .await
        .ok()
        .flatten();
        let Some((stored, title)) = loaded else {
            return;
        };
        let frame = self.rehydrate(canvas_id, stored).await;
        let mut store = self.inner.write();
        Self::prune_unused_empty_locked(&mut store);
        if !store.contains_key(canvas_id) && store.len() >= MAX_CANVAS_COUNT {
            return;
        }
        let entry = store
            .entry(canvas_id.to_string())
            .or_insert_with(CanvasEntry::new);
        // A frame published while this one loaded is newer: keep it.
        if entry.current.is_none() {
            entry.current = Some(frame.clone());
            if entry.title.is_none() {
                entry.title = title;
            }
            let _ = entry.tx.send(CanvasEvent::Frame(frame));
        }
    }

    /// The history of `canvas_id`, oldest first, without frame content: from
    /// the archive when it keeps this canvas, else from memory.
    pub async fn history_meta(&self, canvas_id: &str) -> Vec<FrameMeta> {
        match self.archive_for(canvas_id) {
            Some(archive) => {
                let id = canvas_id.to_string();
                tokio::task::spawn_blocking(move || {
                    archive.flush();
                    archive.history(&id)
                })
                .await
                .unwrap_or_default()
            }
            None => self.history(canvas_id).iter().map(meta_of).collect(),
        }
    }

    /// One frame of `canvas_id` by id, ready to show.
    pub async fn frame(&self, canvas_id: &str, frame_id: &str) -> Option<CanvasFrame> {
        {
            let store = self.inner.read();
            if let Some(entry) = store.get(canvas_id) {
                let in_memory = entry
                    .current
                    .iter()
                    .chain(entry.history.iter())
                    .find(|frame| frame.frame_id == frame_id);
                if let Some(frame) = in_memory {
                    return Some(frame.clone());
                }
            }
        }
        let archive = self.archive_for(canvas_id)?;
        let (id, wanted) = (canvas_id.to_string(), frame_id.to_string());
        let stored = tokio::task::spawn_blocking(move || {
            archive.flush();
            archive.frame(&id, &wanted)
        })
        .await
        .ok()
        .flatten()?;
        Some(self.rehydrate(canvas_id, stored).await)
    }

    /// Every canvas in memory or on disk, with `owner`'s only when given,
    /// sorted by id.
    pub async fn list_all(&self, owner: Option<&str>) -> Vec<CanvasInfo> {
        let mut infos = self.list_info();
        // Release the lock before awaiting.
        let archive = self.archive.read().clone();
        if let Some(archive) = archive {
            let owners: Vec<String> = match owner {
                Some(owner) => vec![owner.to_string()],
                None => archive.owners(),
            };
            let stored = tokio::task::spawn_blocking(move || {
                archive.flush();
                owners
                    .iter()
                    .flat_map(|owner| archive.canvases(owner))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for canvas in stored {
                if infos.iter().any(|info| info.canvas_id == canvas.canvas_id) {
                    continue;
                }
                infos.push(CanvasInfo {
                    canvas_id: canvas.canvas_id,
                    title: canvas.title,
                    content_type: Some(canvas.latest.content_type),
                    bytes: canvas.latest.bytes,
                    frame_id: Some(canvas.latest.frame_id),
                    updated_at: Some(canvas.latest.timestamp),
                    viewers: 0,
                });
            }
        }
        if let Some(owner) = owner {
            infos.retain(|info| canvas_owner(&info.canvas_id) == owner);
        }
        infos.sort_by(|a, b| a.canvas_id.cmp(&b.canvas_id));
        infos
    }

    /// Push a new frame to a canvas. Creates the canvas if it does not exist.
    /// Returns `None` if the maximum canvas count has been reached and this is a new canvas.
    pub fn render(
        &self,
        canvas_id: &str,
        content_type: &str,
        content: &str,
    ) -> Option<CanvasFrame> {
        self.render_frame(canvas_id, new_frame(content_type, content))
    }

    /// Replace exact snippets of the current frame's source and publish the
    /// result as a new full frame of the same content type. All edits apply
    /// in order or none do.
    pub fn patch(&self, canvas_id: &str, edits: &[CanvasEdit]) -> Result<CanvasFrame, PatchError> {
        if edits.is_empty() {
            return Err(PatchError::NoEdits);
        }
        let keep_history = self.archive_for(canvas_id).is_none();
        let frame = {
            let mut store = self.inner.write();
            let entry = store.get_mut(canvas_id).ok_or(PatchError::Empty)?;
            let current = entry.current.as_ref().ok_or(PatchError::Empty)?;
            let content = apply_edits(&current.content, edits)?;
            let frame = new_frame(&current.content_type, &content);
            entry.push(frame.clone(), keep_history);
            frame
        };
        self.archive_frame(canvas_id, &frame);
        Ok(frame)
    }

    /// Publish `frame` like [`Self::render`]. Returns `None` if the maximum
    /// canvas count has been reached and this is a new canvas.
    pub fn render_frame(&self, canvas_id: &str, frame: CanvasFrame) -> Option<CanvasFrame> {
        let keep_history = self.archive_for(canvas_id).is_none();
        {
            let mut store = self.inner.write();
            Self::prune_unused_empty_locked(&mut store);
            // Enforce canvas count limit for new canvases.
            if !store.contains_key(canvas_id) && store.len() >= MAX_CANVAS_COUNT {
                return None;
            }
            store
                .entry(canvas_id.to_string())
                .or_insert_with(CanvasEntry::new)
                .push(frame.clone(), keep_history);
        }
        self.archive_frame(canvas_id, &frame);
        Some(frame)
    }

    /// Publish `frame` only if the canvas still shows `base_frame_id`, so a
    /// change prepared outside the lock never overwrites a newer frame.
    pub fn commit_over(
        &self,
        canvas_id: &str,
        base_frame_id: &str,
        frame: CanvasFrame,
    ) -> Result<CanvasFrame, PatchError> {
        let keep_history = self.archive_for(canvas_id).is_none();
        {
            let mut store = self.inner.write();
            let entry = store.get_mut(canvas_id).ok_or(PatchError::Changed)?;
            match &entry.current {
                Some(current) if current.frame_id == base_frame_id => {}
                _ => return Err(PatchError::Changed),
            }
            entry.push(frame.clone(), keep_history);
        }
        self.archive_frame(canvas_id, &frame);
        Ok(frame)
    }

    /// Name a canvas for `list`; an empty title removes it.
    pub fn set_title(&self, canvas_id: &str, title: &str) {
        let title = title.trim();
        let title = (!title.is_empty()).then(|| truncate_chars(title.to_string(), 120));
        if let Some(entry) = self.inner.write().get_mut(canvas_id) {
            entry.title = title.clone();
        }
        if let Some(archive) = self.archive_for(canvas_id) {
            archive.set_title(canvas_id, title);
        }
    }

    /// Every canvas that has content or a viewer, sorted by id.
    pub fn list_info(&self) -> Vec<CanvasInfo> {
        let store = self.inner.read();
        let mut infos: Vec<CanvasInfo> = store
            .iter()
            .filter(|(_, entry)| entry.current.is_some() || entry.tx.receiver_count() > 0)
            .map(|(id, entry)| CanvasInfo {
                canvas_id: id.clone(),
                title: entry.title.clone(),
                content_type: entry.current.as_ref().map(|f| f.content_type.clone()),
                bytes: entry.current.as_ref().map_or(0, |f| f.authored().len()),
                frame_id: entry.current.as_ref().map(|f| f.frame_id.clone()),
                updated_at: entry.current.as_ref().map(|f| f.timestamp.clone()),
                viewers: entry.tx.receiver_count(),
            })
            .collect();
        infos.sort_by(|a, b| a.canvas_id.cmp(&b.canvas_id));
        infos
    }

    /// Get the current (most recent) frame for a canvas.
    pub fn snapshot(&self, canvas_id: &str) -> Option<CanvasFrame> {
        let store = self.inner.read();
        store.get(canvas_id).and_then(|entry| entry.current.clone())
    }

    /// Get the frame history for a canvas.
    pub fn history(&self, canvas_id: &str) -> Vec<CanvasFrame> {
        let store = self.inner.read();
        store
            .get(canvas_id)
            .map(|entry| entry.history.clone())
            .unwrap_or_default()
    }

    /// Remove one frame of `canvas_id`, from memory and from the archive.
    /// When it was the current frame the one before it becomes current; when
    /// it was the last, the canvas is left empty. Viewers are told either
    /// way. `None` when the canvas has no such frame.
    pub async fn remove_frame(&self, canvas_id: &str, frame_id: &str) -> Option<RemovedFrame> {
        // From the archive first: it decides what is current next.
        let mut found = false;
        let mut stored_next = None;
        if let Some(archive) = self.archive_for(canvas_id) {
            let (id, wanted) = (canvas_id.to_string(), frame_id.to_string());
            let (existed, latest) = tokio::task::spawn_blocking(move || {
                archive.flush();
                let existed = archive.frame(&id, &wanted).is_some();
                if existed {
                    archive.remove_frame(&id, &wanted);
                    archive.flush();
                }
                (existed, archive.latest(&id).map(|(frame, _)| frame))
            })
            .await
            .unwrap_or((false, None));
            found = existed;
            stored_next = Some(latest);
        }
        let archived_next = match stored_next {
            Some(Some(stored)) => Some(Some(self.rehydrate(canvas_id, stored).await)),
            Some(None) => Some(None),
            None => None,
        };

        let mut store = self.inner.write();
        let Some(entry) = store.get_mut(canvas_id) else {
            return found.then(|| RemovedFrame {
                current: archived_next.flatten(),
            });
        };
        if let Some(index) = entry.history.iter().position(|f| f.frame_id == frame_id) {
            entry.history.remove(index);
            found = true;
        }
        if entry
            .current
            .as_ref()
            .is_some_and(|current| current.frame_id == frame_id)
        {
            entry.current = match archived_next {
                Some(next) => next,
                None => entry.history.last().cloned(),
            };
            found = true;
        }
        if !found {
            return None;
        }
        let current = entry.current.clone();
        if current.is_none() {
            entry.title = None;
        }
        let _ = entry.tx.send(CanvasEvent::Removed {
            frame_id: frame_id.to_string(),
            current: current.clone(),
        });
        if current.is_none() && entry.history.is_empty() && entry.tx.receiver_count() == 0 {
            store.remove(canvas_id);
        }
        Some(RemovedFrame { current })
    }

    /// Clear a canvas (removes current content and history).
    ///
    /// When the canvas has no remaining viewers, the empty entry is removed so it
    /// no longer occupies a slot toward the maximum canvas count.
    pub fn clear(&self, canvas_id: &str) -> bool {
        if let Some(archive) = self.archive_for(canvas_id) {
            archive.clear(canvas_id);
        }
        let mut store = self.inner.write();
        let Some(entry) = store.get_mut(canvas_id) else {
            return false;
        };
        entry.current = None;
        entry.history.clear();
        entry.title = None;
        // Send an empty frame to signal clear to subscribers.
        let _ = entry.tx.send(CanvasEvent::Frame(new_frame("clear", "")));
        if entry.tx.receiver_count() == 0 {
            store.remove(canvas_id);
        }
        true
    }

    /// Subscribe to real-time updates for a canvas.
    /// Creates the canvas entry if it does not exist (subject to canvas count limit).
    /// Returns `None` if the canvas does not exist and the limit has been reached.
    pub fn subscribe(&self, canvas_id: &str) -> Option<broadcast::Receiver<CanvasEvent>> {
        let mut store = self.inner.write();
        Self::prune_unused_empty_locked(&mut store);

        // Enforce canvas count limit for new entries.
        if !store.contains_key(canvas_id) && store.len() >= MAX_CANVAS_COUNT {
            return None;
        }

        let entry = store
            .entry(canvas_id.to_string())
            .or_insert_with(CanvasEntry::new);
        Some(entry.tx.subscribe())
    }

    /// List all canvas IDs that currently have content.
    pub fn list(&self) -> Vec<String> {
        let store = self.inner.read();
        store
            .iter()
            .filter(|(_, entry)| entry.current.is_some())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Broadcast a control request to the canvas's viewers and register it as
    /// pending. Fails at once when no viewer is connected.
    pub fn request(
        &self,
        canvas_id: &str,
        kind: CanvasRequestKind,
        expression: Option<String>,
    ) -> Result<PendingRequest, RequestError> {
        self.request_with_timeout(canvas_id, kind, expression, None)
    }

    /// [`Self::request`] telling the viewer how long it may run the request.
    pub fn request_with_timeout(
        &self,
        canvas_id: &str,
        kind: CanvasRequestKind,
        expression: Option<String>,
        timeout_ms: Option<u64>,
    ) -> Result<PendingRequest, RequestError> {
        self.send_request(canvas_id, kind, expression, timeout_ms, None)
    }

    /// Ask the viewers for a screenshot, of the whole frame or of `region`
    /// (page CSS px `[x, y, width, height]`).
    pub fn request_screenshot(
        &self,
        canvas_id: &str,
        region: Option<[f64; 4]>,
    ) -> Result<PendingRequest, RequestError> {
        self.send_request(canvas_id, CanvasRequestKind::Screenshot, None, None, region)
    }

    fn send_request(
        &self,
        canvas_id: &str,
        kind: CanvasRequestKind,
        expression: Option<String>,
        timeout_ms: Option<u64>,
        region: Option<[f64; 4]>,
    ) -> Result<PendingRequest, RequestError> {
        let store = self.inner.read();
        let entry = store.get(canvas_id).ok_or(RequestError::NoViewer)?;
        if entry.tx.receiver_count() == 0 {
            return Err(RequestError::NoViewer);
        }

        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock();
            if pending.len() >= MAX_PENDING_REQUESTS {
                return Err(RequestError::TooMany);
            }
            pending.insert(
                request_id.clone(),
                Pending {
                    canvas_id: canvas_id.to_string(),
                    kind,
                    tx,
                },
            );
        }
        let request = PendingRequest {
            request_id: request_id.clone(),
            rx,
            pending: self.pending.clone(),
        };
        let _ = entry.tx.send(CanvasEvent::Control(CanvasControl {
            request_id,
            kind,
            expression,
            timeout_ms,
            region,
        }));
        Ok(request)
    }

    /// Complete a pending request with a viewer's answer. The first valid
    /// answer wins; a malformed one is refused and the request keeps waiting.
    pub fn resolve(
        &self,
        canvas_id: &str,
        request_id: &str,
        payload: Option<String>,
        error: Option<String>,
    ) -> Result<(), ResolveError> {
        self.resolve_with_area(canvas_id, request_id, payload, error, None)
    }

    /// [`Self::resolve`] with the part of the page a screenshot shows.
    pub fn resolve_with_area(
        &self,
        canvas_id: &str,
        request_id: &str,
        payload: Option<String>,
        error: Option<String>,
        area: Option<CapturedArea>,
    ) -> Result<(), ResolveError> {
        let kind = {
            let pending = self.pending.lock();
            match pending.get(request_id) {
                Some(entry) if entry.canvas_id == canvas_id => entry.kind,
                _ => return Err(ResolveError::NotPending),
            }
        };

        let result = if let Some(error) = error {
            Err(truncate_chars(error, MAX_ERROR_CHARS))
        } else {
            match kind {
                CanvasRequestKind::Eval => Ok(CanvasResponse::Text(truncate_chars(
                    payload.unwrap_or_default(),
                    MAX_EVAL_RESULT_CHARS,
                ))),
                // A window opened before the upgrade answers any request it does
                // not know with a screenshot.
                CanvasRequestKind::Outline
                    if payload
                        .as_deref()
                        .is_some_and(|p| p.starts_with("data:image/")) =>
                {
                    Err(
                        "the Canvas window runs an older dashboard that cannot do this; \
                         ask the user to reload it"
                            .to_string(),
                    )
                }
                CanvasRequestKind::Outline => Ok(CanvasResponse::Text(truncate_chars(
                    payload.unwrap_or_default(),
                    MAX_EVAL_RESULT_CHARS,
                ))),
                CanvasRequestKind::Screenshot => {
                    let payload = payload.ok_or_else(|| {
                        ResolveError::Invalid("screenshot answer has no payload".into())
                    })?;
                    if area.is_some_and(|a| a.region[2] == 0 || a.region[3] == 0) {
                        return Err(ResolveError::Invalid(
                            "screenshot area has no width or height".into(),
                        ));
                    }
                    let mut image = decode_screenshot(&payload).map_err(ResolveError::Invalid)?;
                    image.area = area;
                    Ok(CanvasResponse::Image(image))
                }
            }
        };

        let entry = self
            .pending
            .lock()
            .remove(request_id)
            .ok_or(ResolveError::NotPending)?;
        // The waiting call may have just given up; that is not the viewer's fault.
        let _ = entry.tx.send(result);
        Ok(())
    }

    /// Drop empty canvases that have no live subscribers so they stop counting
    /// toward the maximum canvas count.
    fn prune_unused_empty_locked(store: &mut HashMap<String, CanvasEntry>) {
        store.retain(|_, entry| {
            entry.current.is_some() || !entry.history.is_empty() || entry.tx.receiver_count() > 0
        });
    }
}

/// Keep only file-system-safe characters of a canvas id for a file name.
fn file_stem(canvas_id: &str) -> String {
    let stem: String = canvas_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if stem.is_empty() {
        "canvas".into()
    } else {
        stem
    }
}

fn failure(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: ToolOutput::default(),
        error: Some(message.into()),
    }
}

fn success(text: impl Into<String>) -> ToolResult {
    ToolResult {
        success: true,
        output: text.into().into(),
        error: None,
    }
}

/// `CanvasTool` — agent-callable tool for the Live Canvas (A2UI) system.
pub struct CanvasTool {
    store: CanvasStore,
    default_canvas_id: String,
    /// The agent whose canvases this tool works on; `None` works on any id.
    owner: Option<String>,
    screenshot_dir: Option<PathBuf>,
    policy: Option<Arc<SecurityPolicy>>,
    image_fetcher: Option<Arc<WebFetchTool>>,
    inliner: Arc<ImageInliner>,
}

impl CanvasTool {
    pub fn new(store: CanvasStore) -> Self {
        Self {
            store,
            default_canvas_id: FALLBACK_CANVAS_ID.to_string(),
            owner: None,
            screenshot_dir: None,
            policy: None,
            image_fetcher: None,
            inliner: Arc::new(ImageInliner::new(None, None)),
        }
    }

    /// Work on `agent_alias`'s canvases only: its own canvas `<alias>` is the
    /// default, and any other name becomes `<alias>:<name>`.
    #[must_use]
    pub fn with_agent(mut self, agent_alias: &str) -> Self {
        let alias = agent_alias.trim();
        if !alias.is_empty() {
            self.default_canvas_id = alias.to_string();
            self.owner = Some(alias.to_string());
        }
        self
    }

    /// Let the store show this agent's stored frames with images inlined by
    /// this tool's rules. Call it after the policy and fetcher are set.
    #[must_use]
    pub fn register_inliner(self) -> Self {
        if let Some(owner) = &self.owner {
            self.store.register_inliner(owner, self.inliner.clone());
        }
        self
    }

    /// The store id of the canvas a call names: within this agent's
    /// namespace when the tool has one.
    fn canvas_id(&self, requested: Option<&str>) -> Result<String, String> {
        let Some(requested) = requested.map(str::trim).filter(|id| !id.is_empty()) else {
            return Ok(self.default_canvas_id.clone());
        };
        let Some(owner) = &self.owner else {
            return Ok(requested.to_string());
        };
        if requested == owner || (requested.contains(':') && canvas_owner(requested) == owner) {
            return Ok(requested.to_string());
        }
        if requested.contains(':') {
            return Err(format!(
                "Canvas '{requested}' belongs to agent '{}'; this agent can only use its own \
                 canvases ('{owner}' or '{owner}:<name>').",
                canvas_owner(requested)
            ));
        }
        Ok(format!("{owner}:{requested}"))
    }

    /// Canvas used when a call names none (the agent's own canvas).
    #[must_use]
    pub fn with_default_canvas(mut self, canvas_id: &str) -> Self {
        let canvas_id = canvas_id.trim();
        if !canvas_id.is_empty() {
            self.default_canvas_id = canvas_id.to_string();
        }
        self
    }

    /// Fallback directory screenshots are saved to before they reach the
    /// model, used when no owning agent is set or its temp directory is
    /// unusable.
    #[must_use]
    pub fn with_screenshot_dir(mut self, dir: PathBuf) -> Self {
        self.screenshot_dir = Some(dir);
        self
    }

    /// The agent's policy: decides which local files `content_path` and image
    /// references may read, and whether screenshots go to its temp directory
    /// (`/tmp/zeroclaw/<agent>/screenshots`) instead of the fallback.
    #[must_use]
    pub fn with_policy(mut self, policy: Arc<SecurityPolicy>) -> Self {
        self.policy = Some(policy);
        self.inliner = Arc::new(ImageInliner::new(
            self.policy.clone(),
            self.image_fetcher.clone(),
        ));
        self
    }

    /// Fetcher for http(s) image references, carrying the `web_fetch` domain
    /// and private-host rules. Without one, URLs are left for the browser.
    #[must_use]
    pub fn with_image_fetcher(mut self, fetcher: Arc<WebFetchTool>) -> Self {
        self.image_fetcher = Some(fetcher);
        self.inliner = Arc::new(ImageInliner::new(
            self.policy.clone(),
            self.image_fetcher.clone(),
        ));
        self
    }

    fn request_failure(&self, canvas_id: &str, error: RequestError) -> ToolResult {
        match error {
            RequestError::NoViewer => {
                let watched: Vec<String> = self
                    .store
                    .list_info()
                    .into_iter()
                    .filter(|info| info.viewers > 0)
                    .filter(|info| {
                        self.owner
                            .as_deref()
                            .is_none_or(|owner| canvas_owner(&info.canvas_id) == owner)
                    })
                    .map(|info| info.canvas_id)
                    .collect();
                let open = if watched.is_empty() {
                    "No canvas window is open at all.".to_string()
                } else {
                    format!(
                        "Canvas windows are open on: {}. Render to one of those, or",
                        watched.join(", ")
                    )
                };
                failure(format!(
                    "No canvas viewer is open for '{canvas_id}'. {open} ask the user to show \
                     '{canvas_id}' in the Canvas window (sidebar Canvas icon, canvas dropdown), \
                     then try again."
                ))
            }
            RequestError::TooMany => {
                failure("Too many canvas requests are already waiting; try again shortly.")
            }
        }
    }

    async fn eval(&self, canvas_id: &str, expression: &str, timeout_secs: u64) -> ToolResult {
        let timeout = Duration::from_secs(timeout_secs);
        let request = match self.store.request_with_timeout(
            canvas_id,
            CanvasRequestKind::Eval,
            Some(expression.to_string()),
            Some(timeout.as_millis() as u64),
        ) {
            Ok(request) => request,
            Err(error) => return self.request_failure(canvas_id, error),
        };
        match request.wait(timeout + EVAL_ANSWER_MARGIN).await {
            Some(Ok(CanvasResponse::Text(text))) => success(text),
            Some(Ok(CanvasResponse::Image(_))) => failure("Viewer answered eval with an image"),
            Some(Err(error)) => failure(format!("Eval failed in the canvas viewer: {error}")),
            None => failure(format!(
                "No canvas viewer answered within {}s; the canvas window may have been closed \
                 or the page is busy.",
                (timeout + EVAL_ANSWER_MARGIN).as_secs()
            )),
        }
    }

    /// The authored content a `render` call asks for: `content`, or the file
    /// at `content_path`, with its content type.
    async fn render_input(&self, args: &serde_json::Value) -> Result<(String, String), String> {
        let explicit_type = args.get("content_type").and_then(|v| v.as_str());
        let content = args.get("content").and_then(|v| v.as_str());
        let path = args
            .get("content_path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let (content, inferred) = match (content, path) {
            (Some(_), Some(_)) => {
                return Err("Give either content or content_path, not both".into());
            }
            (None, None) => {
                return Err(
                    "Missing required parameter: content or content_path (for render action)"
                        .into(),
                );
            }
            (Some(content), None) => (content.to_string(), None),
            (None, Some(path)) => {
                let Some(policy) = &self.policy else {
                    return Err("content_path is unavailable: no agent policy to check it".into());
                };
                let bytes = read_permitted_file(policy, path, MAX_CONTENT_SIZE)
                    .await
                    .map_err(|e| format!("content_path: {e}"))?;
                let text = String::from_utf8(bytes)
                    .map_err(|_| format!("content_path: {path} is not UTF-8 text"))?;
                let ext = std::path::Path::new(path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase);
                let inferred = match ext.as_deref() {
                    Some("html" | "htm") => Some("html"),
                    Some("svg") => Some("svg"),
                    Some("md" | "markdown") => Some("markdown"),
                    Some("txt") => Some("text"),
                    _ => None,
                };
                (text, inferred)
            }
        };
        let content_type = explicit_type.or(inferred).unwrap_or("html").to_string();
        if !ALLOWED_CONTENT_TYPES.contains(&content_type.as_str()) {
            return Err(format!(
                "Invalid content_type '{content_type}'. Allowed: {}",
                ALLOWED_CONTENT_TYPES.join(", ")
            ));
        }
        if content.len() > MAX_CONTENT_SIZE {
            return Err(format!(
                "Content exceeds maximum size of {MAX_CONTENT_SIZE} bytes"
            ));
        }
        Ok((content_type, content))
    }

    async fn render(&self, canvas_id: &str, args: &serde_json::Value) -> ToolResult {
        let mode = match args
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("replace")
        {
            "replace" => RenderMode::Replace,
            "append" => RenderMode::Append,
            "prepend" => RenderMode::Prepend,
            other => {
                return failure(format!(
                    "Invalid mode '{other}'. Allowed: replace, append, prepend"
                ));
            }
        };
        let (content_type, added) = match self.render_input(args).await {
            Ok(input) => input,
            Err(error) => return failure(error),
        };

        let base = match mode {
            RenderMode::Replace => None,
            _ => self.store.snapshot(canvas_id),
        };
        let authored = match &base {
            None => added,
            Some(current) => {
                if current.content_type != content_type {
                    return failure(format!(
                        "Cannot {} {content_type} content to canvas '{canvas_id}', which shows \
                         {}; render with mode=replace instead.",
                        if mode == RenderMode::Append {
                            "append"
                        } else {
                            "prepend"
                        },
                        current.content_type
                    ));
                }
                let combined = combine_sources(&content_type, current.authored(), &added, mode);
                if combined.len() > MAX_CONTENT_SIZE {
                    return failure(format!(
                        "The combined frame exceeds the maximum size of {MAX_CONTENT_SIZE} bytes"
                    ));
                }
                combined
            }
        };

        let inlined = self.inliner.inline(&content_type, &authored).await;
        let summary = inlined.summary();
        let frame = frame_with_source(&content_type, &authored, inlined.content);
        let verb = match mode {
            RenderMode::Replace => "Rendered",
            RenderMode::Append => "Appended",
            RenderMode::Prepend => "Prepended",
        };
        let published = match &base {
            None => self.store.render_frame(canvas_id, frame).ok_or_else(|| {
                format!(
                    "Maximum canvas count ({MAX_CANVAS_COUNT}) reached. Clear unused canvases first."
                )
            }),
            Some(current) => self
                .store
                .commit_over(canvas_id, &current.frame_id, frame)
                .map_err(|e| format!("{verb} nothing to canvas '{canvas_id}': {e}")),
        };
        if published.is_ok()
            && let Some(title) = args.get("title").and_then(|v| v.as_str())
        {
            self.store.set_title(canvas_id, title);
        }
        match published {
            Ok(frame) => success(format!(
                "{verb} {content_type} content to canvas '{canvas_id}' (frame: {}, {} bytes){summary}",
                frame.frame_id,
                authored.len()
            )),
            Err(error) => failure(error),
        }
    }

    async fn update(&self, canvas_id: &str, edits: &[CanvasEdit]) -> ToolResult {
        let fail = |e: PatchError| {
            failure(format!(
                "Update of canvas '{canvas_id}' failed, nothing changed: {e}"
            ))
        };
        let Some(current) = self.store.snapshot(canvas_id) else {
            return failure(format!(
                "Update of canvas '{canvas_id}' failed, nothing changed: {}. {}",
                PatchError::Empty,
                self.no_frame_hint(canvas_id).await
            ));
        };
        let authored = match apply_edits(current.authored(), edits) {
            Ok(authored) => authored,
            Err(e) => return fail(e),
        };
        let inlined = self.inliner.inline(&current.content_type, &authored).await;
        let summary = inlined.summary();
        let frame = frame_with_source(&current.content_type, &authored, inlined.content);
        match self.store.commit_over(canvas_id, &current.frame_id, frame) {
            Ok(frame) => success(format!(
                "Applied {} edit(s) to canvas '{canvas_id}' (frame: {}, {} bytes){summary}",
                edits.len(),
                frame.frame_id,
                authored.len()
            )),
            Err(e) => fail(e),
        }
    }

    /// What to tell an agent that named a canvas with no frame: which of its
    /// canvases have one, and that a frame id is not a canvas id.
    async fn no_frame_hint(&self, canvas_id: &str) -> String {
        let canvases: Vec<String> = self
            .store
            .list_all(self.owner.as_deref())
            .await
            .into_iter()
            .filter(|info| info.frame_id.is_some() && info.canvas_id != canvas_id)
            .map(|info| info.canvas_id)
            .collect();
        let known = if canvases.is_empty() {
            "No canvas has content.".to_string()
        } else {
            format!("Canvases with content: {}.", canvases.join(", "))
        };
        format!(
            "{known} canvas_id names a canvas, not a frame: to show or edit an earlier frame, \
             call load_frame with its frame_id."
        )
    }

    /// Find `wanted`, a whole frame id or a prefix of one, in the history of
    /// `canvases`: the canvas holding it and the full frame id.
    async fn find_frame(
        &self,
        canvases: &[String],
        wanted: &str,
    ) -> Result<(String, String), String> {
        let mut hits: Vec<(String, String)> = Vec::new();
        for canvas in canvases {
            for meta in self.store.history_meta(canvas).await {
                if meta.frame_id == wanted {
                    return Ok((canvas.clone(), meta.frame_id));
                }
                if wanted.len() >= MIN_FRAME_PREFIX && meta.frame_id.starts_with(wanted) {
                    hits.push((canvas.clone(), meta.frame_id));
                }
            }
        }
        match hits.len() {
            1 => Ok(hits.remove(0)),
            0 => {
                let place = match canvases {
                    [only] => format!("canvas '{only}'"),
                    _ => "this agent's canvases".to_string(),
                };
                let short = if wanted.len() < MIN_FRAME_PREFIX {
                    format!(" (a prefix needs at least {MIN_FRAME_PREFIX} characters)")
                } else {
                    String::new()
                };
                Err(format!(
                    "No frame '{wanted}' in the history of {place}{short}."
                ))
            }
            _ => Err(format!(
                "Frame prefix '{wanted}' matches {} frames ({}); give more of the frame id.",
                hits.len(),
                hits.iter()
                    .map(|(canvas, id)| format!("{id} on '{canvas}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// Make an earlier frame the current one again, as a new frame at the
    /// end of the history, so `update` edits it. Without `canvas_id` the
    /// frame is looked up in all of this agent's canvases.
    async fn load_frame(&self, canvas_id: Option<&str>, frame_id: &str) -> ToolResult {
        let canvases: Vec<String> = match canvas_id {
            Some(id) => vec![id.to_string()],
            None => self
                .store
                .list_all(self.owner.as_deref())
                .await
                .into_iter()
                .map(|info| info.canvas_id)
                .collect(),
        };
        let (canvas_id, frame_id) = match self.find_frame(&canvases, frame_id).await {
            Ok(found) => found,
            Err(error) => return failure(error),
        };
        let canvas_id = canvas_id.as_str();
        self.store.ensure_loaded(canvas_id).await;
        let Some(frame) = self.store.frame(canvas_id, &frame_id).await else {
            return failure(format!(
                "Frame '{frame_id}' of canvas '{canvas_id}' could not be read."
            ));
        };
        let already = self
            .store
            .snapshot(canvas_id)
            .is_some_and(|current| current.frame_id == frame_id);
        let (shown, note) = if already {
            (frame, "It is already the current frame".to_string())
        } else {
            let copy =
                frame_with_source(&frame.content_type, frame.authored(), frame.content.clone());
            match self.store.render_frame(canvas_id, copy) {
                Some(shown) => (
                    shown,
                    format!("Loaded frame {frame_id} as the current frame"),
                ),
                None => {
                    return failure(format!(
                        "Maximum canvas count ({MAX_CANVAS_COUNT}) reached. Clear unused canvases first."
                    ));
                }
            }
        };
        let authored = shown.authored();
        let (content, truncated) = snapshot_content(authored);
        let mut body = json!({
            "canvas_id": canvas_id,
            "frame_id": shown.frame_id,
            "loaded_from": frame_id,
            "content_type": shown.content_type,
            "content": content,
            "timestamp": shown.timestamp,
            "note": format!("{note}; update now edits it (canvas_id '{canvas_id}')."),
        });
        if truncated {
            body["truncated"] = json!(format!(
                "showing the first {} of {} bytes",
                content.len(),
                authored.len()
            ));
        }
        success(serde_json::to_string_pretty(&body).unwrap_or_else(|_| content.to_string()))
    }

    async fn outline(&self, canvas_id: &str) -> ToolResult {
        // The viewer shows the live frame while it reads (live-canvas R21).
        let Some(frame) = self.store.snapshot(canvas_id) else {
            return failure(format!(
                "Canvas '{canvas_id}' is empty; render something before asking for its outline."
            ));
        };
        let request = match self
            .store
            .request(canvas_id, CanvasRequestKind::Outline, None)
        {
            Ok(request) => request,
            Err(error) => return self.request_failure(canvas_id, error),
        };
        match request.wait(OUTLINE_TIMEOUT).await {
            Some(Ok(CanvasResponse::Text(text))) => success(format!(
                "Outline of canvas '{canvas_id}', current frame {}.\n{text}",
                frame.frame_id
            )),
            Some(Ok(CanvasResponse::Image(_))) => {
                failure("Viewer answered the outline with an image")
            }
            Some(Err(error)) => failure(format!("Outline failed in the canvas viewer: {error}")),
            None => failure(format!(
                "No canvas viewer answered within {}s; the canvas window may be closed or busy.",
                OUTLINE_TIMEOUT.as_secs()
            )),
        }
    }

    async fn screenshot(&self, canvas_id: &str, region: Option<[f64; 4]>) -> ToolResult {
        let Some(fallback) = self.screenshot_dir.clone() else {
            return failure("Canvas screenshots are unavailable: no workspace to save them in.");
        };
        // The viewer shows the live frame while it captures (live-canvas R21).
        let Some(captured) = self.store.snapshot(canvas_id).map(|frame| frame.frame_id) else {
            return failure(format!(
                "Canvas '{canvas_id}' is empty; render something before taking a screenshot."
            ));
        };
        let request = match self.store.request_screenshot(canvas_id, region) {
            Ok(request) => request,
            Err(error) => return self.request_failure(canvas_id, error),
        };
        let image = match request.wait(SCREENSHOT_TIMEOUT).await {
            Some(Ok(CanvasResponse::Image(image))) => image,
            Some(Ok(CanvasResponse::Text(_))) => {
                return failure("Viewer answered the screenshot with text");
            }
            Some(Err(error)) => {
                return failure(format!("Screenshot failed in the canvas viewer: {error}"));
            }
            None => {
                return failure(format!(
                    "No canvas viewer answered within {}s; the canvas window may be closed or busy.",
                    SCREENSHOT_TIMEOUT.as_secs()
                ));
            }
        };

        let dir = match &self.policy {
            Some(policy) => {
                policy.agent_file_dir(zeroclaw_config::policy::AGENT_TEMP_SCREENSHOTS, &fallback)
            }
            None => fallback,
        };
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            return failure(format!("Failed to create the screenshot directory: {e}"));
        }
        let ext = if image.format == "png" { "png" } else { "jpg" };
        let name = format!(
            "{}-{}-{}.{ext}",
            file_stem(canvas_id),
            chrono::Utc::now().format("%Y%m%d_%H%M%S"),
            &uuid::Uuid::new_v4().simple().to_string()[..8],
        );
        let path = dir.join(name);
        if let Err(e) = tokio::fs::write(&path, &image.bytes).await {
            return failure(format!("Failed to save the screenshot: {e}"));
        }

        let target = path.display().to_string();
        let what = match region {
            Some(r) => format!(
                "region {} (page CSS px x,y,width,height) of canvas '{canvas_id}'",
                r.iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            None => match image.area {
                Some(CapturedArea {
                    region: [x, y, w, h],
                    page: [pw, ph],
                }) if [x, y, w, h] != [0, 0, pw, ph] => format!(
                    "canvas '{canvas_id}' trimmed to its drawn content, region {x},{y},{w},{h} \
                     (page CSS px x,y,width,height) of the {pw}x{ph} page"
                ),
                _ => format!("canvas '{canvas_id}' as the user sees it"),
            },
        };
        success(format!(
            "Captured {what}, current frame {captured}: {}x{} {}, {} bytes, saved to {target}",
            image.width,
            image.height,
            image.format,
            image.bytes.len()
        ))
        .with_attachment(RenderedMarker {
            target,
            kind: MarkerKind::Image,
        })
    }
}

/// The screenshot `region` argument: absent, or four finite numbers
/// `[x, y, width, height]` with x, y >= 0 and a positive width and height.
fn parse_region(value: Option<&serde_json::Value>) -> Result<Option<[f64; 4]>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let usage = "region must be [x, y, width, height] in page CSS px: four numbers, x and y >= 0, \
                 width and height > 0";
    let items = value.as_array().ok_or(usage)?;
    let numbers: Vec<f64> = items.iter().filter_map(serde_json::Value::as_f64).collect();
    if items.len() != 4 || numbers.len() != 4 || numbers.iter().any(|n| !n.is_finite()) {
        return Err(usage.to_string());
    }
    let [x, y, w, h] = [numbers[0], numbers[1], numbers[2], numbers[3]];
    if x < 0.0 || y < 0.0 || w <= 0.0 || h <= 0.0 {
        return Err(usage.to_string());
    }
    Ok(Some([x, y, w, h]))
}

#[async_trait]
impl Tool for CanvasTool {
    fn name(&self) -> &str {
        "canvas"
    }

    fn description(&self) -> &str {
        "Show content (HTML, SVG, Markdown, text) to the user on a live web canvas and read back \
         what they see. Actions: render (content, or content_path to a file; mode=replace by \
         default, or append/prepend to the current frame), update (change part of the current \
         frame: edits=[{old_text,new_text}], each old_text must occur exactly once in the \
         current source; prefer it over render for small changes), snapshot (current source), \
         load_frame (frame_id: make an earlier frame of the history current again and get its \
         source; then update edits it; the whole frame_id or a prefix of it, canvas_id may be \
         omitted), list (all canvases and whether a window shows them), clear, eval (run JavaScript inside \
         the live html frame and get its JSON result; timeout_secs), screenshot (capture the \
         current frame as rendered in the user's browser and see it as an image, trimmed to what is drawn; \
         region=[x,y,width,height] in page CSS px captures only that area, enlarged when small: use it to read what the user \
         selected, whose message gives each box's page numbers, before answering about it), outline (the current \
         frame's visible elements as text: tag, id/class, text and laid-out box; much cheaper than a \
         screenshot, use it to check positions, alignment and gaps between parts, or to find the \
         element to change; it does not show how things look). Images: in html/svg \
         just write <img src=\"/local/path.jpg\"> or <img src=\"https://...\"> (SVG <image href> \
         too); the server reads or downloads the file, inlines it, and the render result lists \
         each image with its format and pixel size, so no extra eval is needed to confirm it. \
         Never build or paste base64 yourself. Scripts: inline <script> always runs; \
         <script src=\"https://...\"> (e.g. a CDN library) and fetch() work only when the operator \
         set [canvas] allow_network = true. If a library does not load, put it in the page \
         itself (download it, then render with content_path; up to 10 MB). eval, screenshot and outline \
         need the user's Canvas window open on that canvas. canvas_id defaults to this agent's \
         own canvas; any other name is another canvas of this agent. A frame_id (as render and \
         update report it) is never a canvas_id. Canvases and their \
         history survive restarts."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "description": "Action to perform on the canvas.",
                    "enum": ["render", "update", "snapshot", "load_frame", "list", "clear", "eval", "screenshot", "outline"]
                },
                "canvas_id": {
                    "type": "string",
                    "description": "Canvas to act on (a canvas name such as 'notes', never a frame id). \
                        Omit to use this agent's own canvas; for load_frame, omit to search all of \
                        this agent's canvases."
                },
                "frame_id": {
                    "type": "string",
                    "description": "For load_frame: the frame to make current again, as render or \
                        update reported it (the whole id or at least its first 4 characters)."
                },
                "content_type": {
                    "type": "string",
                    "description": "Content type for render: html (default), svg, markdown, or text. \
                        With content_path it defaults from the file extension.",
                    "enum": ["html", "svg", "markdown", "text"]
                },
                "content": {
                    "type": "string",
                    "description": "Content to render. Image references (<img src>, SVG <image href>) \
                        may be local file paths or http(s) URLs; the server inlines them."
                },
                "content_path": {
                    "type": "string",
                    "description": "For render, instead of content: a file to read the content from \
                        (absolute, or relative to the workspace). Use it for large pages."
                },
                "title": {
                    "type": "string",
                    "description": "For render: a short name for this canvas, shown by list. \
                        Kept until another render gives one or the canvas is cleared."
                },
                "mode": {
                    "type": "string",
                    "description": "For render: replace the frame (default), or append/prepend the \
                        content inside the current frame's <body> (html) or <svg> (svg).",
                    "enum": ["replace", "append", "prepend"]
                },
                "edits": {
                    "type": "array",
                    "description": "For update: exact replacements applied in order to the current frame source; all or nothing.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_text": {"type": "string", "description": "Text that occurs exactly once in the current source."},
                            "new_text": {"type": "string", "description": "Replacement text (empty deletes)."}
                        },
                        "required": ["old_text", "new_text"]
                    }
                },
                "expression": {
                    "type": "string",
                    "description": "JavaScript expression for eval, run in the live html frame; may be async. \
                        Its value is returned JSON-serialized."
                },
                "region": {
                    "type": "array",
                    "description": "For screenshot: capture only this area, [x, y, width, height] in page \
                        CSS px from the page's top-left (the 'page' numbers of a Canvas selection). \
                        Omit for everything drawn on the canvas, without the blank page around it.",
                    "items": {"type": "number"},
                    "minItems": 4,
                    "maxItems": 4
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "For eval: how long the expression may run (default 10, max 60).",
                    "minimum": 1,
                    "maximum": 60
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let Some(action) = args.get("action").and_then(|v| v.as_str()) else {
            return Ok(failure(format!(
                "Missing required parameter: action (one of: {})",
                ACTIONS.join(", ")
            )));
        };

        let canvas_id = match self.canvas_id(args.get("canvas_id").and_then(|v| v.as_str())) {
            Ok(id) => id,
            Err(error) => return Ok(failure(error)),
        };
        let canvas_id = canvas_id.as_str();
        if action != "list" {
            self.store.ensure_loaded(canvas_id).await;
        }

        let result = match action {
            "render" => self.render(canvas_id, &args).await,

            "update" => {
                let edits: Vec<CanvasEdit> = match args.get("edits") {
                    Some(value) => match serde_json::from_value(value.clone()) {
                        Ok(edits) => edits,
                        Err(e) => {
                            return Ok(failure(format!(
                                "Invalid edits: expected [{{old_text, new_text}}]: {e}"
                            )));
                        }
                    },
                    None => {
                        return Ok(failure(
                            "Missing required parameter: edits (for update action)",
                        ));
                    }
                };
                self.update(canvas_id, &edits).await
            }

            "snapshot" => match self.store.snapshot(canvas_id) {
                Some(frame) => {
                    let authored = frame.authored();
                    let (content, truncated) = snapshot_content(authored);
                    let mut body = json!({
                        "frame_id": frame.frame_id,
                        "content_type": frame.content_type,
                        "content": content,
                        "timestamp": frame.timestamp,
                    });
                    if truncated {
                        body["truncated"] = json!(format!(
                            "showing the first {} of {} bytes",
                            content.len(),
                            authored.len()
                        ));
                    }
                    success(
                        serde_json::to_string_pretty(&body).unwrap_or_else(|_| content.to_string()),
                    )
                }
                None => failure(format!(
                    "Canvas '{canvas_id}' has no frame. {}",
                    self.no_frame_hint(canvas_id).await
                )),
            },

            "load_frame" => {
                let Some(frame_id) = args
                    .get("frame_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                else {
                    return Ok(failure(
                        "Missing required parameter: frame_id (for load_frame action)",
                    ));
                };
                let named = args
                    .get("canvas_id")
                    .and_then(|v| v.as_str())
                    .is_some_and(|id| !id.trim().is_empty());
                self.load_frame(named.then_some(canvas_id), frame_id).await
            }

            "list" => {
                let infos = self.store.list_all(self.owner.as_deref()).await;
                if infos.is_empty() {
                    success("No canvases have content or an open window.")
                } else {
                    success(serde_json::to_string_pretty(&infos).unwrap_or_default())
                }
            }

            "clear" => {
                if self.store.clear(canvas_id) {
                    success(format!("Canvas '{canvas_id}' cleared"))
                } else {
                    success(format!("Canvas '{canvas_id}' was already empty"))
                }
            }

            "eval" => {
                let Some(expression) = args.get("expression").and_then(|v| v.as_str()) else {
                    return Ok(failure(
                        "Missing required parameter: expression (for eval action)",
                    ));
                };
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(EVAL_TIMEOUT_DEFAULT_SECS)
                    .clamp(1, EVAL_TIMEOUT_MAX_SECS);
                self.eval(canvas_id, expression, timeout_secs).await
            }

            "outline" => self.outline(canvas_id).await,
            "screenshot" => match parse_region(args.get("region")) {
                Ok(region) => self.screenshot(canvas_id, region).await,
                Err(message) => failure(message),
            },

            other => failure(format!(
                "Unknown action: '{other}'. Valid actions: {}",
                ACTIONS.join(", ")
            )),
        };
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_store_render_and_snapshot() {
        let store = CanvasStore::new();
        let frame = store.render("test", "html", "<h1>Hello</h1>").unwrap();
        assert_eq!(frame.content_type, "html");
        assert_eq!(frame.content, "<h1>Hello</h1>");

        let snapshot = store.snapshot("test").unwrap();
        assert_eq!(snapshot.frame_id, frame.frame_id);
        assert_eq!(snapshot.content, "<h1>Hello</h1>");
    }

    #[test]
    fn canvas_store_snapshot_empty_returns_none() {
        let store = CanvasStore::new();
        assert!(store.snapshot("nonexistent").is_none());
    }

    #[tokio::test]
    async fn canvas_tool_renders_into_shared_store() {
        let gateway_store = CanvasStore::new();
        let tool = CanvasTool::new(gateway_store.clone());

        let result = tool
            .execute(json!({
                "action": "render",
                "canvas_id": "default",
                "content_type": "html",
                "content": "<h1>from chat</h1>",
            }))
            .await
            .unwrap();
        assert!(result.success, "render failed: {:?}", result.error);

        let seen = gateway_store
            .snapshot("default")
            .expect("frame must be visible via the shared gateway store");
        assert_eq!(seen.content, "<h1>from chat</h1>");
    }

    #[test]
    fn canvas_store_clear_removes_content() {
        let store = CanvasStore::new();
        store.render("test", "html", "<p>content</p>");
        assert!(store.snapshot("test").is_some());

        let cleared = store.clear("test");
        assert!(cleared);
        assert!(store.snapshot("test").is_none());
    }

    #[test]
    fn canvas_store_clear_nonexistent_returns_false() {
        let store = CanvasStore::new();
        assert!(!store.clear("nonexistent"));
    }

    #[test]
    fn canvas_store_history_tracks_frames() {
        let store = CanvasStore::new();
        store.render("test", "html", "frame1");
        store.render("test", "html", "frame2");
        store.render("test", "html", "frame3");

        let history = store.history("test");
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].content, "frame1");
        assert_eq!(history[2].content, "frame3");
    }

    #[test]
    fn canvas_store_history_limit_enforced() {
        let store = CanvasStore::new();
        for i in 0..60 {
            store.render("test", "html", &format!("frame{i}"));
        }

        let history = store.history("test");
        assert_eq!(history.len(), MAX_HISTORY_FRAMES);
        // Oldest frames should have been dropped
        assert_eq!(history[0].content, "frame10");
    }

    #[test]
    fn canvas_store_list_returns_canvas_ids() {
        let store = CanvasStore::new();
        store.render("alpha", "html", "a");
        store.render("beta", "svg", "b");

        let mut ids = store.list();
        ids.sort();
        assert_eq!(ids, vec!["alpha", "beta"]);
    }

    #[test]
    fn canvas_store_subscribe_receives_updates() {
        let store = CanvasStore::new();
        let mut rx = store.subscribe("test").unwrap();
        store.render("test", "html", "<p>live</p>");

        let CanvasEvent::Frame(frame) = rx.try_recv().unwrap() else {
            panic!("expected a frame event");
        };
        assert_eq!(frame.content, "<p>live</p>");
    }

    #[tokio::test]
    async fn canvas_tool_render_action() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({
                "action": "render",
                "canvas_id": "test",
                "content_type": "html",
                "content": "<h1>Hello World</h1>"
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("Rendered html content"));

        let snapshot = store.snapshot("test").unwrap();
        assert_eq!(snapshot.content, "<h1>Hello World</h1>");
    }

    #[tokio::test]
    async fn canvas_tool_snapshot_action() {
        let store = CanvasStore::new();
        store.render("test", "html", "<p>snap</p>");
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "snapshot", "canvas_id": "test"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("<p>snap</p>"));
    }

    #[tokio::test]
    async fn canvas_tool_snapshot_empty() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "snapshot", "canvas_id": "empty"}))
            .await
            .unwrap();
        assert!(!result.success);
        let error = result.error.unwrap();
        assert!(error.contains("has no frame"));
        assert!(error.contains("load_frame"));
    }

    #[tokio::test]
    async fn a_frame_id_given_as_canvas_id_names_the_real_canvases() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_agent("zero");
        let frame = store.render("zero", "html", "<p>one</p>").unwrap();
        let short = &frame.frame_id[..8];
        let snapshot = tool
            .execute(json!({"action": "snapshot", "canvas_id": short}))
            .await
            .unwrap();
        assert!(!snapshot.success);
        let error = snapshot.error.unwrap();
        assert!(error.contains(&format!("'zero:{short}' has no frame")));
        assert!(error.contains("Canvases with content: zero."));

        let update = tool
            .execute(json!({"action": "update", "canvas_id": short,
                "edits": [{"old_text": "one", "new_text": "two"}]}))
            .await
            .unwrap();
        assert!(!update.success);
        assert!(update.error.unwrap().contains("load_frame"));
    }

    #[tokio::test]
    async fn load_frame_makes_an_earlier_frame_current_for_update() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_agent("zero");
        let one = store.render("zero", "html", "<p>one</p>").unwrap();
        store.render("zero", "html", "<p>two</p>").unwrap();
        store.render("zero:notes", "html", "<p>notes</p>").unwrap();

        // A prefix, no canvas_id: found in the agent's canvases.
        let loaded = tool
            .execute(json!({"action": "load_frame", "frame_id": &one.frame_id[..8]}))
            .await
            .unwrap();
        assert!(loaded.success, "{:?}", loaded.error);
        let body: serde_json::Value = serde_json::from_str(&loaded.output.to_string()).unwrap();
        assert_eq!(body["canvas_id"], "zero");
        assert_eq!(body["loaded_from"], one.frame_id.as_str());
        assert_eq!(body["content"], "<p>one</p>");
        let current = store.snapshot("zero").unwrap();
        assert_ne!(current.frame_id, one.frame_id);
        assert_eq!(body["frame_id"], current.frame_id.as_str());
        assert_eq!(current.content, "<p>one</p>");
        // Kept in the history: one, two, the loaded copy.
        assert_eq!(store.history_meta("zero").await.len(), 3);

        let updated = tool
            .execute(json!({"action": "update",
                "edits": [{"old_text": "one", "new_text": "uno"}]}))
            .await
            .unwrap();
        assert!(updated.success, "{:?}", updated.error);
        assert_eq!(store.snapshot("zero").unwrap().content, "<p>uno</p>");

        // Loading the current frame publishes nothing new.
        let current = store.snapshot("zero").unwrap();
        let again = tool
            .execute(json!({"action": "load_frame", "canvas_id": "zero",
                "frame_id": current.frame_id}))
            .await
            .unwrap();
        assert!(again.success);
        assert!(
            again
                .output
                .to_string()
                .contains("already the current frame")
        );
        assert_eq!(store.history_meta("zero").await.len(), 4);
    }

    #[tokio::test]
    async fn load_frame_refuses_unknown_short_and_other_agents_frames() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_agent("zero");
        store.render("zero", "html", "<p>mine</p>").unwrap();
        let theirs = store.render("ivar", "html", "<p>theirs</p>").unwrap();

        let missing = tool.execute(json!({"action": "load_frame"})).await.unwrap();
        assert!(missing.error.unwrap().contains("frame_id"));

        let other = tool
            .execute(json!({"action": "load_frame", "frame_id": theirs.frame_id}))
            .await
            .unwrap();
        assert!(!other.success);
        assert!(other.error.unwrap().contains("No frame"));
        assert_eq!(store.snapshot("ivar").unwrap().frame_id, theirs.frame_id);

        let short = tool
            .execute(json!({"action": "load_frame", "frame_id": "ab"}))
            .await
            .unwrap();
        assert!(short.error.unwrap().contains("at least 4 characters"));
    }

    #[tokio::test]
    async fn load_frame_reads_a_frame_kept_only_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let first = archived_store(dir.path());
        let one = first.render("zero", "html", "<p>one</p>").unwrap();
        first.render("zero", "html", "<p>two</p>").unwrap();
        settle(&first);

        // A restarted gateway: nothing in memory yet.
        let second = archived_store(dir.path());
        let tool = CanvasTool::new(second.clone()).with_agent("zero");
        let loaded = tool
            .execute(json!({"action": "load_frame", "frame_id": one.frame_id}))
            .await
            .unwrap();
        assert!(loaded.success, "{:?}", loaded.error);
        assert_eq!(second.snapshot("zero").unwrap().content, "<p>one</p>");
        assert_eq!(second.history_meta("zero").await.len(), 3);
    }

    #[tokio::test]
    async fn canvas_tool_clear_action() {
        let store = CanvasStore::new();
        store.render("test", "html", "<p>clear me</p>");
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({"action": "clear", "canvas_id": "test"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("cleared"));
        assert!(store.snapshot("test").is_none());
    }

    #[tokio::test]
    async fn canvas_tool_unknown_action() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store);
        let result = tool.execute(json!({"action": "invalid"})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("Unknown action"));
    }

    #[tokio::test]
    async fn canvas_tool_missing_action() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("action"));
    }

    #[tokio::test]
    async fn canvas_tool_render_missing_content() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "render", "canvas_id": "test"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("content"));
    }

    #[tokio::test]
    async fn canvas_tool_render_content_too_large() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store);
        let big_content = "x".repeat(MAX_CONTENT_SIZE + 1);
        let result = tool
            .execute(json!({
                "action": "render",
                "canvas_id": "test",
                "content": big_content
            }))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("maximum size"));
    }

    #[tokio::test]
    async fn canvas_tool_default_canvas_id() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({
                "action": "render",
                "content_type": "html",
                "content": "<p>default</p>"
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(store.snapshot("default").is_some());
    }

    #[test]
    fn canvas_store_enforces_max_canvas_count() {
        let store = CanvasStore::new();
        // Create MAX_CANVAS_COUNT canvases
        for i in 0..MAX_CANVAS_COUNT {
            assert!(
                store
                    .render(&format!("canvas_{i}"), "html", "content")
                    .is_some()
            );
        }
        // The next new canvas should be rejected
        assert!(store.render("one_too_many", "html", "content").is_none());
        // But rendering to an existing canvas should still work
        assert!(store.render("canvas_0", "html", "updated").is_some());
    }

    #[test]
    fn canvas_store_list_omits_empty_canvases_and_clear_frees_slots() {
        let store = CanvasStore::new();
        assert!(store.render("keep", "html", "<p>hi</p>").is_some());
        assert!(store.render("drop", "html", "<p>bye</p>").is_some());
        assert!(store.subscribe("view-only").is_some());

        let mut listed = store.list();
        listed.sort();
        assert_eq!(listed, vec!["drop".to_string(), "keep".to_string()]);

        assert!(store.clear("drop"));
        let mut listed = store.list();
        listed.sort();
        assert_eq!(listed, vec!["keep".to_string()]);

        // Fill the remaining slots after clearing one without viewers.
        for i in 0..(MAX_CANVAS_COUNT - 2) {
            // keep + view-only still occupy slots; drop was removed.
            assert!(
                store.render(&format!("fill_{i}"), "html", "x").is_some(),
                "expected fill_{i} to fit after clear freed a slot"
            );
        }
    }

    #[tokio::test]
    async fn canvas_tool_eval_missing_expression() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "eval", "canvas_id": "test"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("expression"));
    }

    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE,
    ];

    fn png_data_uri(bytes: &[u8]) -> String {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    /// Answer the next control request seen on `rx` with `answer`.
    fn answer_next(
        store: CanvasStore,
        mut rx: broadcast::Receiver<CanvasEvent>,
        answer: impl FnOnce(&CanvasControl) -> (Option<String>, Option<String>) + Send + 'static,
    ) -> tokio::task::JoinHandle<CanvasControl> {
        zeroclaw_spawn::spawn!(async move {
            loop {
                if let CanvasEvent::Control(control) = rx.recv().await.unwrap() {
                    let (payload, error) = answer(&control);
                    store
                        .resolve("test", &control.request_id, payload, error)
                        .unwrap();
                    return control;
                }
            }
        })
    }

    #[tokio::test]
    async fn canvas_tool_eval_without_viewer_fails_fast() {
        let store = CanvasStore::new();
        store.render("test", "html", "<p>x</p>");
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({"action": "eval", "canvas_id": "test", "expression": "1"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("No canvas viewer"));
        // The request never entered history or replaced the current frame.
        assert_eq!(store.snapshot("test").unwrap().content, "<p>x</p>");
        assert_eq!(store.history("test").len(), 1);
    }

    #[tokio::test]
    async fn canvas_tool_eval_round_trip_returns_viewer_result() {
        let store = CanvasStore::new();
        store.render("test", "html", "<title>t</title>");
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |control| {
            assert_eq!(control.kind, CanvasRequestKind::Eval);
            assert_eq!(control.expression.as_deref(), Some("document.title"));
            (Some("\"t\"".into()), None)
        });
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({"action": "eval", "canvas_id": "test", "expression": "document.title"}))
            .await
            .unwrap();
        viewer.await.unwrap();
        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.output.as_str(), "\"t\"");
        assert_eq!(
            store.history("test").len(),
            1,
            "control traffic stays out of history"
        );
        assert_eq!(store.snapshot("test").unwrap().content, "<title>t</title>");
    }

    #[tokio::test]
    async fn canvas_tool_eval_surfaces_viewer_error() {
        let store = CanvasStore::new();
        store.render("test", "svg", "<svg/>");
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |_| {
            (None, Some("content_type 'svg' is not scriptable".into()))
        });
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "eval", "canvas_id": "test", "expression": "1"}))
            .await
            .unwrap();
        viewer.await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("not scriptable"));
    }

    #[test]
    fn resolve_refuses_unknown_wrong_canvas_and_second_answers() {
        let store = CanvasStore::new();
        store.render("test", "html", "x");
        let _rx = store.subscribe("test").unwrap();
        assert_eq!(
            store.resolve("test", "nope", Some("1".into()), None),
            Err(ResolveError::NotPending)
        );
        let request = store
            .request("test", CanvasRequestKind::Eval, Some("1".into()))
            .unwrap();
        let id = request.request_id().to_string();
        assert_eq!(
            store.resolve("other", &id, Some("1".into()), None),
            Err(ResolveError::NotPending)
        );
        assert_eq!(store.resolve("test", &id, Some("1".into()), None), Ok(()));
        assert_eq!(
            store.resolve("test", &id, Some("2".into()), None),
            Err(ResolveError::NotPending)
        );
    }

    #[test]
    fn dropped_request_is_withdrawn() {
        let store = CanvasStore::new();
        store.render("test", "html", "x");
        let _rx = store.subscribe("test").unwrap();
        let request = store
            .request("test", CanvasRequestKind::Eval, Some("1".into()))
            .unwrap();
        let id = request.request_id().to_string();
        drop(request);
        assert_eq!(
            store.resolve("test", &id, Some("1".into()), None),
            Err(ResolveError::NotPending)
        );
    }

    #[test]
    fn resolve_refuses_malformed_screenshot_and_keeps_waiting() {
        let store = CanvasStore::new();
        store.render("test", "html", "x");
        let _rx = store.subscribe("test").unwrap();
        let request = store
            .request("test", CanvasRequestKind::Screenshot, None)
            .unwrap();
        let id = request.request_id().to_string();
        assert!(matches!(
            store.resolve("test", &id, Some("data:image/gif;base64,AAAA".into()), None),
            Err(ResolveError::Invalid(_))
        ));
        assert_eq!(
            store.resolve("test", &id, Some(png_data_uri(TINY_PNG)), None),
            Ok(())
        );
    }

    #[test]
    fn decode_screenshot_validates_type_size_and_dimensions() {
        let image = decode_screenshot(&png_data_uri(TINY_PNG)).unwrap();
        assert_eq!((image.format, image.width, image.height), ("png", 2, 3));

        // Declared jpeg, actually png.
        let mislabeled = png_data_uri(TINY_PNG).replace("image/png", "image/jpeg");
        assert!(
            decode_screenshot(&mislabeled)
                .unwrap_err()
                .contains("declared")
        );

        // Too wide.
        let mut wide = TINY_PNG.to_vec();
        wide[16..20].copy_from_slice(&(MAX_SCREENSHOT_EDGE + 1).to_be_bytes());
        assert!(
            decode_screenshot(&png_data_uri(&wide))
                .unwrap_err()
                .contains("px")
        );

        // Too large.
        let mut big = TINY_PNG.to_vec();
        big.resize(MAX_SCREENSHOT_BYTES + 1, 0);
        assert!(
            decode_screenshot(&png_data_uri(&big))
                .unwrap_err()
                .contains("maximum size")
        );

        assert!(decode_screenshot("https://example.com/x.png").is_err());
    }

    #[tokio::test]
    async fn canvas_tool_screenshot_saves_and_attaches_image() {
        let dir = tempfile::tempdir().unwrap();
        let store = CanvasStore::new();
        let shown = store.render("test", "html", "<p>x</p>").unwrap();
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |control| {
            assert_eq!(control.kind, CanvasRequestKind::Screenshot);
            (Some(png_data_uri(TINY_PNG)), None)
        });
        let tool = CanvasTool::new(store).with_screenshot_dir(dir.path().join("shots"));
        let result = tool
            .execute(json!({"action": "screenshot", "canvas_id": "test"}))
            .await
            .unwrap();
        viewer.await.unwrap();
        assert!(result.success, "{:?}", result.error);
        // Names the frame it captured, so a selection on another frame shows.
        assert!(
            result
                .output
                .to_string()
                .contains(&format!("current frame {}", shown.frame_id))
        );
        let attachments = result.output.attachments();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].kind, MarkerKind::Image);
        let saved = std::fs::read(&attachments[0].target).unwrap();
        assert_eq!(saved, TINY_PNG);
        assert!(attachments[0].target.ends_with(".png"));
    }

    #[tokio::test]
    async fn canvas_tool_screenshot_sends_a_region_and_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = CanvasStore::new();
        store.render("test", "html", "<p>x</p>");
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |_| (Some(png_data_uri(TINY_PNG)), None));
        let tool = CanvasTool::new(store).with_screenshot_dir(dir.path().join("shots"));
        let result = tool
            .execute(json!({"action": "screenshot", "canvas_id": "test",
                "region": [236, 1259, 660, 249.5]}))
            .await
            .unwrap();
        let control = viewer.await.unwrap();
        assert!(result.success, "{:?}", result.error);
        assert_eq!(control.region, Some([236.0, 1259.0, 660.0, 249.5]));
        // The viewer reads it as `region: [x, y, w, h]`.
        let wire = serde_json::to_value(&control).unwrap();
        assert_eq!(wire["region"], json!([236.0, 1259.0, 660.0, 249.5]));
        assert!(
            result
                .output
                .as_str()
                .contains("Captured region 236,1259,660,249.5 (page CSS px x,y,width,height)"),
            "{}",
            result.output.as_str()
        );
    }

    #[tokio::test]
    async fn canvas_tool_screenshot_says_which_part_of_the_page_it_shows() {
        let shot = |area: Option<CapturedArea>| async move {
            let dir = tempfile::tempdir().unwrap();
            let store = CanvasStore::new();
            store.render("test", "html", "<p>x</p>");
            let mut rx = store.subscribe("test").unwrap();
            let answering = store.clone();
            let viewer = zeroclaw_spawn::spawn!(async move {
                let CanvasEvent::Control(control) = rx.recv().await.unwrap() else {
                    panic!("expected a control event");
                };
                answering.resolve_with_area(
                    "test",
                    &control.request_id,
                    Some(png_data_uri(TINY_PNG)),
                    None,
                    area,
                )
            });
            let tool = CanvasTool::new(store).with_screenshot_dir(dir.path().join("shots"));
            let result = tool
                .execute(json!({"action": "screenshot", "canvas_id": "test"}))
                .await
                .unwrap();
            assert_eq!(viewer.await.unwrap(), Ok(()));
            result.output.as_str().to_string()
        };
        let trimmed = shot(Some(CapturedArea {
            region: [307, 484, 632, 632],
            page: [1246, 1600],
        }))
        .await;
        assert!(
            trimmed.contains(
                "trimmed to its drawn content, region 307,484,632,632 \
                 (page CSS px x,y,width,height) of the 1246x1600 page"
            ),
            "{trimmed}"
        );
        // Nothing trimmed, or a dashboard that does not report the area.
        let whole = shot(Some(CapturedArea {
            region: [0, 0, 1246, 1600],
            page: [1246, 1600],
        }))
        .await;
        assert!(whole.contains("as the user sees it"), "{whole}");
        assert!(shot(None).await.contains("as the user sees it"));
    }

    #[tokio::test]
    async fn canvas_tool_outline_returns_the_viewers_text_and_names_the_frame() {
        let store = CanvasStore::new();
        let shown = store.render("test", "svg", "<svg/>").unwrap();
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |control| {
            assert_eq!(control.kind, CanvasRequestKind::Outline);
            (Some("ellipse[1] 1,2,3,4".into()), None)
        });
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "outline", "canvas_id": "test"}))
            .await
            .unwrap();
        let control = viewer.await.unwrap();
        assert_eq!(serde_json::to_value(&control).unwrap()["kind"], "outline");
        assert!(result.success, "{:?}", result.error);
        let text = result.output.as_str();
        assert!(text.contains(&shown.frame_id) && text.ends_with("ellipse[1] 1,2,3,4"));
    }

    #[tokio::test]
    async fn canvas_tool_outline_asks_for_a_reload_when_an_old_window_sends_an_image() {
        let store = CanvasStore::new();
        store.render("test", "svg", "<svg/>");
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |_| (Some(png_data_uri(TINY_PNG)), None));
        let result = CanvasTool::new(store)
            .execute(json!({"action": "outline", "canvas_id": "test"}))
            .await
            .unwrap();
        viewer.await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("reload"));
    }

    #[tokio::test]
    async fn canvas_tool_outline_needs_a_frame_and_an_open_window() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone());
        let ask = || tool.execute(json!({"action": "outline", "canvas_id": "test"}));
        assert!(ask().await.unwrap().error.unwrap().contains("empty"));
        store.render("test", "svg", "<svg/>");
        assert!(ask().await.unwrap().error.unwrap().contains("viewer"));
    }

    #[test]
    fn resolve_refuses_an_empty_screenshot_area_and_keeps_waiting() {
        let store = CanvasStore::new();
        store.render("test", "html", "x");
        let _rx = store.subscribe("test").unwrap();
        let request = store
            .request("test", CanvasRequestKind::Screenshot, None)
            .unwrap();
        let id = request.request_id().to_string();
        let answer = |region| {
            store.resolve_with_area(
                "test",
                &id,
                Some(png_data_uri(TINY_PNG)),
                None,
                Some(CapturedArea {
                    region,
                    page: [100, 100],
                }),
            )
        };
        assert!(matches!(
            answer([0, 0, 0, 10]),
            Err(ResolveError::Invalid(_))
        ));
        assert_eq!(answer([0, 0, 10, 10]), Ok(()));
    }

    #[test]
    fn screenshot_region_must_be_four_numbers_inside_the_page() {
        assert_eq!(parse_region(None), Ok(None));
        assert_eq!(parse_region(Some(&json!(null))), Ok(None));
        assert_eq!(
            parse_region(Some(&json!([0, 0, 10, 5]))),
            Ok(Some([0.0, 0.0, 10.0, 5.0]))
        );
        for bad in [
            json!([1, 2, 3]),
            json!([1, 2, 3, 4, 5]),
            json!("1,2,3,4"),
            json!([1, 2, "3", 4]),
            json!([-1, 0, 10, 10]),
            json!([0, 0, 0, 10]),
        ] {
            assert!(parse_region(Some(&bad)).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn canvas_tool_screenshot_refuses_a_bad_region_without_asking_the_viewer() {
        let dir = tempfile::tempdir().unwrap();
        let store = CanvasStore::new();
        store.render("test", "html", "<p>x</p>");
        let _rx = store.subscribe("test").unwrap();
        let tool = CanvasTool::new(store).with_screenshot_dir(dir.path().to_path_buf());
        let result = tool
            .execute(json!({"action": "screenshot", "canvas_id": "test", "region": [0, 0, 10]}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(
            result
                .error
                .unwrap()
                .contains("region must be [x, y, width, height]")
        );
    }

    #[tokio::test]
    async fn canvas_tool_screenshot_of_empty_canvas_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = CanvasStore::new();
        let _rx = store.subscribe("test").unwrap();
        let tool = CanvasTool::new(store).with_screenshot_dir(dir.path().to_path_buf());
        let result = tool
            .execute(json!({"action": "screenshot", "canvas_id": "test"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("empty"));
    }

    #[tokio::test]
    async fn canvas_tool_update_patches_current_frame() {
        let store = CanvasStore::new();
        store.render("test", "html", "<h1>Old</h1><b>$12</b>");
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({
                "action": "update",
                "canvas_id": "test",
                "edits": [
                    {"old_text": "Old", "new_text": "New"},
                    {"old_text": "$12", "new_text": "$24"}
                ]
            }))
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        let frame = store.snapshot("test").unwrap();
        assert_eq!(frame.content, "<h1>New</h1><b>$24</b>");
        assert_eq!(frame.content_type, "html");
        assert_eq!(store.history("test").len(), 2);
    }

    #[test]
    fn snapshot_content_cuts_long_sources_on_a_char_boundary() {
        assert_eq!(snapshot_content("<p>short</p>"), ("<p>short</p>", false));
        // 'é' is two bytes, so the limit falls inside a character.
        let long = format!("a{}", "é".repeat(MAX_SNAPSHOT_CHARS));
        let (cut, truncated) = snapshot_content(&long);
        assert!(truncated);
        assert!(cut.len() <= MAX_SNAPSHOT_CHARS);
        assert!(cut.len() >= MAX_SNAPSHOT_CHARS - 1);
        assert!(long.starts_with(cut));
    }

    #[test]
    fn patch_is_all_or_nothing() {
        let store = CanvasStore::new();
        store.render("test", "svg", "<a/><a/><b/>");
        let edit = |old: &str, new: &str| CanvasEdit {
            old_text: old.into(),
            new_text: new.into(),
        };
        assert_eq!(
            store.patch("test", &[edit("<b/>", "<c/>"), edit("<a/>", "")]),
            Err(PatchError::Ambiguous(2, 2))
        );
        assert_eq!(
            store.patch("test", &[edit("<z/>", "")]),
            Err(PatchError::NotFound(1))
        );
        assert_eq!(
            store.patch("test", &[edit("", "x")]),
            Err(PatchError::EmptyOldText(1))
        );
        assert_eq!(store.patch("test", &[]), Err(PatchError::NoEdits));
        assert_eq!(
            store.patch("missing", &[edit("a", "b")]),
            Err(PatchError::Empty)
        );
        let huge = "x".repeat(MAX_CONTENT_SIZE);
        assert_eq!(
            store.patch("test", &[edit("<b/>", &huge)]),
            Err(PatchError::TooLarge)
        );
        assert_eq!(store.snapshot("test").unwrap().content, "<a/><a/><b/>");
        assert_eq!(store.history("test").len(), 1);
    }

    #[tokio::test]
    async fn canvas_tool_defaults_to_configured_canvas() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_default_canvas("zero");
        let result = tool
            .execute(json!({"action": "render", "content": "<p>mine</p>"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(store.snapshot("zero").is_some());
        assert!(store.snapshot("default").is_none());

        let blank = CanvasTool::new(store.clone()).with_default_canvas("  ");
        blank
            .execute(json!({"action": "render", "content": "<p>d</p>"}))
            .await
            .unwrap();
        assert!(store.snapshot("default").is_some());
    }

    #[tokio::test]
    async fn canvas_tool_render_rejects_unknown_content_type() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(json!({"action": "render", "content_type": "eval", "content": "1"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(store.snapshot("default").is_none());
    }

    fn png_1x1() -> Vec<u8> {
        vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00,
        ]
    }

    fn workspace_policy(workspace: &std::path::Path) -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy {
            workspace_dir: workspace.to_path_buf(),
            forbidden_paths: Vec::new(),
            ..SecurityPolicy::default()
        })
    }

    #[tokio::test]
    async fn render_inlines_local_images_but_snapshot_and_update_keep_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(workspace.join("pic.png"), png_1x1()).unwrap();
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_policy(workspace_policy(&workspace));

        let result = tool
            .execute(json!({"action": "render", "canvas_id": "test",
                "content": "<h1>A</h1><img src=\"pic.png\">"}))
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        assert!(
            result.output.contains("pic.png: inlined"),
            "{}",
            result.output
        );
        let frame = store.snapshot("test").unwrap();
        assert!(frame.content.contains("src=\"data:image/png;base64,"));
        assert_eq!(frame.authored(), "<h1>A</h1><img src=\"pic.png\">");

        let snap = tool
            .execute(json!({"action": "snapshot", "canvas_id": "test"}))
            .await
            .unwrap();
        assert!(snap.output.contains("pic.png"));
        assert!(
            !snap.output.contains("base64"),
            "the model never sees base64"
        );

        let updated = tool
            .execute(json!({"action": "update", "canvas_id": "test",
                "edits": [{"old_text": "<h1>A</h1>", "new_text": "<h1>B</h1>"}]}))
            .await
            .unwrap();
        assert!(updated.success, "{:?}", updated.error);
        let frame = store.snapshot("test").unwrap();
        assert!(
            frame
                .content
                .starts_with("<h1>B</h1><img src=\"data:image/png;base64,")
        );
        assert_eq!(frame.authored(), "<h1>B</h1><img src=\"pic.png\">");
    }

    #[tokio::test]
    async fn render_reads_content_path_and_infers_the_type() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(workspace.join("chart.svg"), "<svg><rect/></svg>").unwrap();
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_policy(workspace_policy(&workspace));

        let result = tool
            .execute(json!({"action": "render", "canvas_id": "test", "content_path": "chart.svg"}))
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        let frame = store.snapshot("test").unwrap();
        assert_eq!(frame.content_type, "svg");
        assert_eq!(frame.content, "<svg><rect/></svg>");

        let both = tool
            .execute(json!({"action": "render", "content": "x", "content_path": "chart.svg"}))
            .await
            .unwrap();
        assert!(both.error.unwrap().contains("not both"));

        let missing = tool
            .execute(json!({"action": "render", "content_path": "nope.html"}))
            .await
            .unwrap();
        assert!(missing.error.unwrap().contains("content_path"));
    }

    #[tokio::test]
    async fn content_path_without_policy_is_refused() {
        let tool = CanvasTool::new(CanvasStore::new());
        let result = tool
            .execute(json!({"action": "render", "content_path": "/etc/hostname"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("no agent policy"));
    }

    #[tokio::test]
    async fn render_append_and_prepend_go_inside_body() {
        let store = CanvasStore::new();
        store.render("test", "html", "<html><body><p>chart</p></body></html>");
        let tool = CanvasTool::new(store.clone());

        let appended = tool
            .execute(
                json!({"action": "render", "canvas_id": "test", "mode": "append",
                "content": "<p>after</p>"}),
            )
            .await
            .unwrap();
        assert!(appended.success, "{:?}", appended.error);
        let prepended = tool
            .execute(
                json!({"action": "render", "canvas_id": "test", "mode": "prepend",
                "content": "<p>before</p>"}),
            )
            .await
            .unwrap();
        assert!(prepended.success, "{:?}", prepended.error);
        assert_eq!(
            store.snapshot("test").unwrap().content,
            "<html><body><p>before</p><p>chart</p><p>after</p></body></html>"
        );
        assert_eq!(store.history("test").len(), 3);

        let mismatch = tool
            .execute(
                json!({"action": "render", "canvas_id": "test", "mode": "append",
                "content_type": "svg", "content": "<svg/>"}),
            )
            .await
            .unwrap();
        assert!(mismatch.error.unwrap().contains("mode=replace"));
    }

    #[test]
    fn combine_sources_handles_fragments_svg_and_text() {
        assert_eq!(
            combine_sources("html", "<p>a</p>", "<p>b</p>", RenderMode::Append),
            "<p>a</p>\n<p>b</p>"
        );
        assert_eq!(
            combine_sources(
                "svg",
                "<svg width=\"2\"><rect/></svg>",
                "<circle/>",
                RenderMode::Prepend
            ),
            "<svg width=\"2\"><circle/><rect/></svg>"
        );
        assert_eq!(
            combine_sources("html", "<BODY class=x>a</BODY>", "b", RenderMode::Prepend),
            "<BODY class=x>ba</BODY>"
        );
        assert_eq!(
            combine_sources("text", "one\n", "two", RenderMode::Append),
            "one\ntwo"
        );
    }

    #[test]
    fn commit_over_refuses_a_stale_base() {
        let store = CanvasStore::new();
        let first = store.render("test", "html", "a").unwrap();
        store.render("test", "html", "b").unwrap();
        let stale = store.commit_over("test", &first.frame_id, new_frame("html", "c"));
        assert_eq!(stale.unwrap_err(), PatchError::Changed);
        assert_eq!(store.snapshot("test").unwrap().content, "b");
    }

    #[tokio::test]
    async fn list_reports_content_and_viewers() {
        let store = CanvasStore::new();
        store.render("zero", "html", "<p>x</p>");
        let _viewer = store.subscribe("image-test").unwrap();
        let tool = CanvasTool::new(store.clone());
        let result = tool.execute(json!({"action": "list"})).await.unwrap();
        assert!(result.success);
        let infos: serde_json::Value = serde_json::from_str(result.output.as_str()).unwrap();
        assert_eq!(infos[0]["canvas_id"], "image-test");
        assert_eq!(infos[0]["viewers"], 1);
        assert!(infos[0]["content_type"].is_null());
        assert_eq!(infos[1]["canvas_id"], "zero");
        assert_eq!(infos[1]["bytes"], 8);
        assert_eq!(infos[1]["viewers"], 0);
    }

    #[tokio::test]
    async fn render_title_shows_in_list_until_clear() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone());
        tool.execute(json!({"action": "render", "canvas_id": "c", "content": "a",
            "title": "Sales chart"}))
            .await
            .unwrap();
        tool.execute(json!({"action": "render", "canvas_id": "c", "content": "b"}))
            .await
            .unwrap();
        assert_eq!(store.list_info()[0].title.as_deref(), Some("Sales chart"));
        tool.execute(json!({"action": "clear", "canvas_id": "c"}))
            .await
            .unwrap();
        tool.execute(json!({"action": "render", "canvas_id": "c", "content": "c"}))
            .await
            .unwrap();
        assert_eq!(store.list_info()[0].title, None);
    }

    #[tokio::test]
    async fn no_viewer_error_names_the_watched_canvases() {
        let store = CanvasStore::new();
        store.render("image-test", "html", "<p>x</p>");
        let _viewer = store.subscribe("zero").unwrap();
        let tool = CanvasTool::new(store);
        let result = tool
            .execute(json!({"action": "eval", "canvas_id": "image-test", "expression": "1"}))
            .await
            .unwrap();
        let error = result.error.unwrap();
        assert!(error.contains("open on: zero"), "{error}");
    }

    #[tokio::test]
    async fn eval_sends_its_clamped_timeout_to_the_viewer() {
        let store = CanvasStore::new();
        store.render("test", "html", "<p>x</p>");
        let rx = store.subscribe("test").unwrap();
        let viewer = answer_next(store.clone(), rx, |_| (Some("1".into()), None));
        let tool = CanvasTool::new(store.clone());
        let result = tool
            .execute(
                json!({"action": "eval", "canvas_id": "test", "expression": "1",
                "timeout_secs": 600}),
            )
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        assert_eq!(viewer.await.unwrap().timeout_ms, Some(60_000));
    }

    #[tokio::test]
    async fn missing_action_lists_the_valid_actions() {
        let tool = CanvasTool::new(CanvasStore::new());
        let result = tool.execute(json!({})).await.unwrap();
        let error = result.error.unwrap();
        assert!(
            error.contains("render, update, snapshot, load_frame, list"),
            "{error}"
        );
    }

    #[test]
    fn history_drops_old_frames_past_the_byte_budget() {
        let store = CanvasStore::new();
        let big = "x".repeat(MAX_HISTORY_BYTES / 3 + 1);
        for _ in 0..4 {
            store.render("test", "text", &big);
        }
        assert_eq!(store.history("test").len(), 2);
    }

    struct AgentDirs(PathBuf);

    impl crate::canvas_archive::ArchiveResolver for AgentDirs {
        fn target(&self, owner: &str) -> Option<crate::canvas_archive::ArchiveTarget> {
            matches!(owner, "zero" | "ivar").then(|| crate::canvas_archive::ArchiveTarget {
                db_path: self.0.join(owner).join("canvas.db"),
                max_frames: 200,
            })
        }
        fn owners(&self) -> Vec<String> {
            vec!["ivar".into(), "zero".into()]
        }
    }

    /// Wait for `store`'s queued writes, as a restarted gateway would find them.
    fn settle(store: &CanvasStore) {
        store.archive.read().clone().unwrap().flush();
    }

    fn archived_store(dir: &std::path::Path) -> CanvasStore {
        let store = CanvasStore::new();
        store.set_archive(CanvasArchive::start(Arc::new(AgentDirs(dir.to_path_buf()))));
        store
    }

    #[tokio::test]
    async fn archived_history_survives_a_new_store() {
        let dir = tempfile::tempdir().unwrap();
        let first = archived_store(dir.path());
        let one = first.render("zero", "html", "<p>one</p>").unwrap();
        let two = first.render("zero", "html", "<p>two</p>").unwrap();
        first.set_title("zero", "Mine");
        // Kept on disk, not in memory.
        assert!(first.history("zero").is_empty());
        let ids: Vec<String> = first
            .history_meta("zero")
            .await
            .into_iter()
            .map(|m| m.frame_id)
            .collect();
        assert_eq!(ids, [one.frame_id.clone(), two.frame_id.clone()]);

        // A restarted gateway: nothing in memory until the canvas is used.
        let second = archived_store(dir.path());
        assert!(second.snapshot("zero").is_none());
        second.ensure_loaded("zero").await;
        let current = second.snapshot("zero").unwrap();
        assert_eq!(current.frame_id, two.frame_id);
        assert_eq!(current.content, "<p>two</p>");
        assert_eq!(second.list_info()[0].title.as_deref(), Some("Mine"));
        let earlier = second.frame("zero", &one.frame_id).await.unwrap();
        assert_eq!(earlier.content, "<p>one</p>");
        assert_eq!(second.history_meta("zero").await.len(), 2);
    }

    #[tokio::test]
    async fn clear_removes_the_stored_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = archived_store(dir.path());
        store.render("zero", "html", "<p>one</p>");
        assert!(store.clear("zero"));
        assert!(store.history_meta("zero").await.is_empty());
        settle(&store);
        let restarted = archived_store(dir.path());
        restarted.ensure_loaded("zero").await;
        assert!(restarted.snapshot("zero").is_none());
    }

    #[tokio::test]
    async fn removing_the_current_frame_shows_the_one_before() {
        let dir = tempfile::tempdir().unwrap();
        let store = archived_store(dir.path());
        let mut rx = store.subscribe("zero").unwrap();
        let one = store.render("zero", "html", "<p>one</p>").unwrap();
        let two = store.render("zero", "html", "<p>two</p>").unwrap();
        while rx.try_recv().is_ok() {}

        let removed = store.remove_frame("zero", &two.frame_id).await.unwrap();
        assert_eq!(removed.current.unwrap().frame_id, one.frame_id);
        assert_eq!(store.snapshot("zero").unwrap().frame_id, one.frame_id);
        match rx.try_recv().unwrap() {
            CanvasEvent::Removed { frame_id, current } => {
                assert_eq!(frame_id, two.frame_id);
                assert_eq!(current.unwrap().frame_id, one.frame_id);
            }
            other => panic!("expected Removed, got {other:?}"),
        }
        let ids: Vec<String> = store
            .history_meta("zero")
            .await
            .into_iter()
            .map(|m| m.frame_id)
            .collect();
        assert_eq!(ids, std::slice::from_ref(&one.frame_id));
        assert!(store.remove_frame("zero", &two.frame_id).await.is_none());

        // The last frame leaves the canvas empty, on disk too.
        let removed = store.remove_frame("zero", &one.frame_id).await.unwrap();
        assert!(removed.current.is_none());
        assert!(store.snapshot("zero").is_none());
        settle(&store);
        let restarted = archived_store(dir.path());
        restarted.ensure_loaded("zero").await;
        assert!(restarted.snapshot("zero").is_none());
    }

    #[tokio::test]
    async fn removing_an_older_frame_keeps_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = archived_store(dir.path());
        let one = store.render("zero", "html", "<p>one</p>").unwrap();
        let two = store.render("zero", "html", "<p>two</p>").unwrap();
        let removed = store.remove_frame("zero", &one.frame_id).await.unwrap();
        assert_eq!(removed.current.unwrap().frame_id, two.frame_id);
        assert_eq!(store.history_meta("zero").await.len(), 1);
        assert!(store.frame("zero", &one.frame_id).await.is_none());
    }

    #[tokio::test]
    async fn removing_a_frame_of_a_canvas_kept_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let store = archived_store(dir.path());
        let a = store.render("default", "html", "a").unwrap();
        let b = store.render("default", "html", "b").unwrap();
        let removed = store.remove_frame("default", &b.frame_id).await.unwrap();
        assert_eq!(removed.current.unwrap().frame_id, a.frame_id);
        assert_eq!(store.history("default").len(), 1);
        assert!(store.remove_frame("default", "missing").await.is_none());
        assert!(
            store
                .remove_frame("default", &a.frame_id)
                .await
                .unwrap()
                .current
                .is_none()
        );
        assert!(store.list_info().iter().all(|i| i.canvas_id != "default"));
    }

    #[tokio::test]
    async fn canvases_of_unknown_owners_keep_history_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let store = archived_store(dir.path());
        store.render("default", "html", "a");
        store.render("default", "html", "b");
        assert_eq!(store.history("default").len(), 2);
        assert_eq!(store.history_meta("default").await.len(), 2);
        assert!(!dir.path().join("default").exists());
    }

    #[tokio::test]
    async fn list_all_includes_stored_canvases_and_filters_by_owner() {
        let dir = tempfile::tempdir().unwrap();
        let first = archived_store(dir.path());
        first.render("zero:notes", "markdown", "# n");
        first.render("ivar", "html", "<p>i</p>");
        settle(&first);
        let second = archived_store(dir.path());
        let all: Vec<String> = second
            .list_all(None)
            .await
            .into_iter()
            .map(|i| i.canvas_id)
            .collect();
        assert_eq!(all, ["ivar", "zero:notes"]);
        let mine = second.list_all(Some("zero")).await;
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].content_type.as_deref(), Some("markdown"));
    }

    #[tokio::test]
    async fn an_agent_tool_works_only_on_its_own_canvases() {
        let store = CanvasStore::new();
        let tool = CanvasTool::new(store.clone()).with_agent("zero");
        let render = |id: Option<&str>| {
            let mut args = json!({"action": "render", "content": "<p>x</p>"});
            if let Some(id) = id {
                args["canvas_id"] = json!(id);
            }
            args
        };
        assert!(tool.execute(render(None)).await.unwrap().success);
        assert!(store.snapshot("zero").is_some());
        assert!(tool.execute(render(Some("notes"))).await.unwrap().success);
        assert!(store.snapshot("zero:notes").is_some());
        assert!(
            tool.execute(render(Some("zero:plan")))
                .await
                .unwrap()
                .success
        );
        assert!(store.snapshot("zero:plan").is_some());

        let refused = tool.execute(render(Some("ivar:notes"))).await.unwrap();
        assert!(!refused.success);
        assert!(refused.error.unwrap().contains("belongs to agent 'ivar'"));
        assert!(store.snapshot("ivar:notes").is_none());

        store.render("ivar", "html", "<p>theirs</p>");
        let listed = tool.execute(json!({"action": "list"})).await.unwrap();
        let text = listed.output.to_string();
        assert!(text.contains("zero:notes"));
        assert!(!text.contains("theirs") && !text.contains("\"ivar\""));
    }

    #[tokio::test]
    async fn a_stored_frame_without_an_inliner_shows_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let first = archived_store(dir.path());
        first.render("zero", "html", "<img src=\"/no/such/file.png\">");
        settle(&first);
        let second = archived_store(dir.path());
        // No inliner registered: the stored source is shown as is.
        second.ensure_loaded("zero").await;
        let frame = second.snapshot("zero").unwrap();
        assert_eq!(frame.content, "<img src=\"/no/such/file.png\">");
        assert_eq!(frame.authored(), frame.content);
    }
}
