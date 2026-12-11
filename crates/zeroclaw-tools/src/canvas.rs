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

use crate::image_info::ImageInfoTool;

/// Maximum content size per canvas frame (256 KB).
pub const MAX_CONTENT_SIZE: usize = 256 * 1024;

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

/// How long `eval` waits for a viewer's answer.
const EVAL_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `screenshot` waits for a viewer's answer.
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);

/// Canvas id used when neither the call nor the tool names one.
const FALLBACK_CANVAS_ID: &str = "default";

/// Allowed content types for canvas frames via the REST API.
pub const ALLOWED_CONTENT_TYPES: &[&str] = &["html", "svg", "markdown", "text"];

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
}

/// What a control request asks the viewer to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasRequestKind {
    /// Evaluate a JavaScript expression in the live html frame.
    Eval,
    /// Rasterize the live frame and return it as an image.
    Screenshot,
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
}

/// One item on a canvas's broadcast channel.
#[derive(Debug, Clone)]
pub enum CanvasEvent {
    /// A new frame (including the `clear` signal frame).
    Frame(CanvasFrame),
    /// An eval/screenshot request for connected viewers.
    Control(CanvasControl),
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
}

/// A viewer's successful answer to a control request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasResponse {
    /// Eval result text (JSON-serialized by the viewer).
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
        }
    }
}

/// Per-canvas state: current content + history + broadcast sender.
struct CanvasEntry {
    current: Option<CanvasFrame>,
    history: Vec<CanvasFrame>,
    tx: broadcast::Sender<CanvasEvent>,
}

impl CanvasEntry {
    fn new() -> Self {
        Self {
            current: None,
            history: Vec::new(),
            tx: broadcast::channel(BROADCAST_CAPACITY).0,
        }
    }

    /// Make `frame` current, record it in history and broadcast it.
    fn push(&mut self, frame: CanvasFrame) {
        self.current = Some(frame.clone());
        self.history.push(frame.clone());
        if self.history.len() > MAX_HISTORY_FRAMES {
            let excess = self.history.len() - MAX_HISTORY_FRAMES;
            self.history.drain(..excess);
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
    })
}

/// Shared canvas store — holds all active canvases.
/// Thread-safe and cheaply cloneable (wraps `Arc`).
#[derive(Clone)]
pub struct CanvasStore {
    inner: Arc<RwLock<HashMap<String, CanvasEntry>>>,
    pending: PendingMap,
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
        }
    }

    /// Push a new frame to a canvas. Creates the canvas if it does not exist.
    /// Returns `None` if the maximum canvas count has been reached and this is a new canvas.
    pub fn render(
        &self,
        canvas_id: &str,
        content_type: &str,
        content: &str,
    ) -> Option<CanvasFrame> {
        let frame = new_frame(content_type, content);

        let mut store = self.inner.write();
        Self::prune_unused_empty_locked(&mut store);

        // Enforce canvas count limit for new canvases.
        if !store.contains_key(canvas_id) && store.len() >= MAX_CANVAS_COUNT {
            return None;
        }

        store
            .entry(canvas_id.to_string())
            .or_insert_with(CanvasEntry::new)
            .push(frame.clone());
        Some(frame)
    }

    /// Replace exact snippets of the current frame's source and publish the
    /// result as a new full frame of the same content type. All edits apply
    /// in order or none do.
    pub fn patch(&self, canvas_id: &str, edits: &[CanvasEdit]) -> Result<CanvasFrame, PatchError> {
        if edits.is_empty() {
            return Err(PatchError::NoEdits);
        }
        let mut store = self.inner.write();
        let entry = store.get_mut(canvas_id).ok_or(PatchError::Empty)?;
        let current = entry.current.as_ref().ok_or(PatchError::Empty)?;

        let mut content = current.content.clone();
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

        let frame = new_frame(&current.content_type, &content);
        entry.push(frame.clone());
        Ok(frame)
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

    /// Clear a canvas (removes current content and history).
    ///
    /// When the canvas has no remaining viewers, the empty entry is removed so it
    /// no longer occupies a slot toward the maximum canvas count.
    pub fn clear(&self, canvas_id: &str) -> bool {
        let mut store = self.inner.write();
        let Some(entry) = store.get_mut(canvas_id) else {
            return false;
        };
        entry.current = None;
        entry.history.clear();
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
                CanvasRequestKind::Screenshot => {
                    let payload = payload.ok_or_else(|| {
                        ResolveError::Invalid("screenshot answer has no payload".into())
                    })?;
                    Ok(CanvasResponse::Image(
                        decode_screenshot(&payload).map_err(ResolveError::Invalid)?,
                    ))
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
    screenshot_dir: Option<PathBuf>,
    screenshot_policy: Option<Arc<SecurityPolicy>>,
}

impl CanvasTool {
    pub fn new(store: CanvasStore) -> Self {
        Self {
            store,
            default_canvas_id: FALLBACK_CANVAS_ID.to_string(),
            screenshot_dir: None,
            screenshot_policy: None,
        }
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

    /// Agent policy deciding whether screenshots go to its temp directory
    /// (`/tmp/zeroclaw/<agent>/screenshots`) instead of the fallback.
    #[must_use]
    pub fn with_screenshot_policy(mut self, policy: Arc<SecurityPolicy>) -> Self {
        self.screenshot_policy = Some(policy);
        self
    }

    fn request_failure(&self, canvas_id: &str, error: RequestError) -> ToolResult {
        match error {
            RequestError::NoViewer => failure(format!(
                "No canvas viewer is open for '{canvas_id}'. Ask the user to open the Canvas window \
                 (sidebar Canvas icon) on this canvas, then try again."
            )),
            RequestError::TooMany => {
                failure("Too many canvas requests are already waiting; try again shortly.")
            }
        }
    }

    async fn eval(&self, canvas_id: &str, expression: &str) -> ToolResult {
        let request = match self.store.request(
            canvas_id,
            CanvasRequestKind::Eval,
            Some(expression.to_string()),
        ) {
            Ok(request) => request,
            Err(error) => return self.request_failure(canvas_id, error),
        };
        match request.wait(EVAL_TIMEOUT).await {
            Some(Ok(CanvasResponse::Text(text))) => success(text),
            Some(Ok(CanvasResponse::Image(_))) => failure("Viewer answered eval with an image"),
            Some(Err(error)) => failure(format!("Eval failed in the canvas viewer: {error}")),
            None => failure(format!(
                "No canvas viewer answered within {}s; the canvas window may be closed or busy.",
                EVAL_TIMEOUT.as_secs()
            )),
        }
    }

    async fn screenshot(&self, canvas_id: &str) -> ToolResult {
        let Some(fallback) = self.screenshot_dir.clone() else {
            return failure("Canvas screenshots are unavailable: no workspace to save them in.");
        };
        if self.store.snapshot(canvas_id).is_none() {
            return failure(format!(
                "Canvas '{canvas_id}' is empty; render something before taking a screenshot."
            ));
        }
        let request = match self
            .store
            .request(canvas_id, CanvasRequestKind::Screenshot, None)
        {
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

        let dir = match &self.screenshot_policy {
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
        success(format!(
            "Captured canvas '{canvas_id}' as the user sees it: {}x{} {}, {} bytes, saved to {target}",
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

#[async_trait]
impl Tool for CanvasTool {
    fn name(&self) -> &str {
        "canvas"
    }

    fn description(&self) -> &str {
        "Show content (HTML, SVG, Markdown, text) to the user on a live web canvas and read back \
         what they see. Actions: render (replace the whole canvas), update (change part of the \
         current frame: edits=[{old_text,new_text}], each old_text must occur exactly once in \
         the current source; prefer it over render for small changes), snapshot (current \
         source), clear, eval (run a JavaScript expression inside the live html frame and get \
         its JSON result), screenshot (capture the canvas as rendered in the user's browser and \
         see it as an image). eval and screenshot need the user's Canvas window open. canvas_id \
         defaults to this agent's own canvas."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "description": "Action to perform on the canvas.",
                    "enum": ["render", "update", "snapshot", "clear", "eval", "screenshot"]
                },
                "canvas_id": {
                    "type": "string",
                    "description": "Canvas to act on. Omit to use this agent's own canvas."
                },
                "content_type": {
                    "type": "string",
                    "description": "Content type for render action: html, svg, markdown, or text.",
                    "enum": ["html", "svg", "markdown", "text"]
                },
                "content": {
                    "type": "string",
                    "description": "Full content to render (for render action)."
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
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let Some(action) = args.get("action").and_then(|v| v.as_str()) else {
            return Ok(failure("Missing required parameter: action"));
        };

        let canvas_id = args
            .get("canvas_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(&self.default_canvas_id);

        let result = match action {
            "render" => {
                let content_type = args
                    .get("content_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("html");
                if !ALLOWED_CONTENT_TYPES.contains(&content_type) {
                    return Ok(failure(format!(
                        "Invalid content_type '{content_type}'. Allowed: {}",
                        ALLOWED_CONTENT_TYPES.join(", ")
                    )));
                }
                let Some(content) = args.get("content").and_then(|v| v.as_str()) else {
                    return Ok(failure(
                        "Missing required parameter: content (for render action)",
                    ));
                };
                if content.len() > MAX_CONTENT_SIZE {
                    return Ok(failure(format!(
                        "Content exceeds maximum size of {MAX_CONTENT_SIZE} bytes"
                    )));
                }
                match self.store.render(canvas_id, content_type, content) {
                    Some(frame) => success(format!(
                        "Rendered {content_type} content to canvas '{canvas_id}' (frame: {})",
                        frame.frame_id
                    )),
                    None => failure(format!(
                        "Maximum canvas count ({MAX_CANVAS_COUNT}) reached. Clear unused canvases first."
                    )),
                }
            }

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
                match self.store.patch(canvas_id, &edits) {
                    Ok(frame) => success(format!(
                        "Applied {} edit(s) to canvas '{canvas_id}' (frame: {}, {} bytes)",
                        edits.len(),
                        frame.frame_id,
                        frame.content.len()
                    )),
                    Err(e) => failure(format!(
                        "Update of canvas '{canvas_id}' failed, nothing changed: {e}"
                    )),
                }
            }

            "snapshot" => match self.store.snapshot(canvas_id) {
                Some(frame) => success(
                    serde_json::to_string_pretty(&frame).unwrap_or_else(|_| frame.content.clone()),
                ),
                None => success(format!("Canvas '{canvas_id}' is empty")),
            },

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
                self.eval(canvas_id, expression).await
            }

            "screenshot" => self.screenshot(canvas_id).await,

            other => failure(format!(
                "Unknown action: '{other}'. Valid actions: render, update, snapshot, clear, eval, screenshot"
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
        assert!(result.success);
        assert!(result.output.contains("empty"));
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
        store.render("test", "html", "<p>x</p>");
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
        let attachments = result.output.attachments();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].kind, MarkerKind::Image);
        let saved = std::fs::read(&attachments[0].target).unwrap();
        assert_eq!(saved, TINY_PNG);
        assert!(attachments[0].target.ends_with(".png"));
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
}
