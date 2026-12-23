//! Live Canvas gateway routes — REST + WebSocket for real-time canvas updates.

use super::AppState;
use super::api::require_auth;
use axum::{
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use zeroclaw_tools::canvas::CapturedArea;
use zeroclaw_tools::canvas_archive::{ArchiveResolver, ArchiveTarget};

/// Keeps each configured agent's canvas history in its workspace
/// (`<workspace>/canvas/canvas.db`), sized by `[canvas] history_frames` and
/// the agent's `canvas_history_frames`, read from the live config at each use.
pub struct ConfigArchiveResolver {
    config: zeroclaw_config::live::LiveConfigHandle,
}

impl ConfigArchiveResolver {
    pub fn new(config: zeroclaw_config::live::LiveConfigHandle) -> Self {
        Self { config }
    }
}

impl ArchiveResolver for ConfigArchiveResolver {
    fn target(&self, owner: &str) -> Option<ArchiveTarget> {
        let config = self.config.read();
        config.agents.contains_key(owner).then(|| ArchiveTarget {
            db_path: config.canvas_history_db(owner),
            max_frames: config.canvas_history_frames(owner) as usize,
        })
    }

    fn owners(&self) -> Vec<String> {
        let mut owners: Vec<String> = self.config.read().agents.keys().cloned().collect();
        owners.sort();
        owners
    }
}

/// POST /api/canvas/:id request body.
#[derive(Deserialize)]
pub struct CanvasPostBody {
    pub content_type: Option<String>,
    pub content: String,
}

/// Ceiling for a viewer's answer body: a 512 KB screenshot as base64 plus JSON.
pub const CANVAS_RESULT_BODY_CEILING_BYTES: usize = 1024 * 1024;

/// POST /api/canvas/:id/result request body.
#[derive(Deserialize)]
pub struct CanvasResultBody {
    pub request_id: String,
    pub payload: Option<String>,
    pub error: Option<String>,
    /// For a screenshot without a region: the part of the page it shows.
    pub area: Option<CapturedArea>,
}

/// POST /api/canvas/:id/result — a viewer answers an eval/screenshot request.
///
/// The first valid answer completes the waiting tool call; later answers for
/// the same request get 409.
pub async fn handle_canvas_result(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CanvasResultBody>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    match state.canvas_store.resolve_with_area(
        &id,
        &body.request_id,
        body.payload,
        body.error,
        body.area,
    ) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(zeroclaw_runtime::tools::ResolveError::NotPending) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "No pending canvas request with this id" })),
        )
            .into_response(),
        Err(zeroclaw_runtime::tools::ResolveError::Invalid(reason)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": reason })),
        )
            .into_response(),
    }
}

/// Serialize a broadcast event into its WebSocket message.
/// `allow_network` is `[canvas] allow_network`, read when the frame is sent,
/// so the viewer builds the frame's CSP from the setting in force now.
fn event_message(
    canvas_id: &str,
    event: zeroclaw_runtime::tools::CanvasEvent,
    allow_network: bool,
) -> serde_json::Value {
    match event {
        zeroclaw_runtime::tools::CanvasEvent::Frame(frame) => serde_json::json!({
            "type": "frame",
            "canvas_id": canvas_id,
            "frame": frame,
            "allow_network": allow_network,
        }),
        zeroclaw_runtime::tools::CanvasEvent::Control(request) => serde_json::json!({
            "type": "control",
            "canvas_id": canvas_id,
            "request": request,
        }),
        zeroclaw_runtime::tools::CanvasEvent::Removed { frame_id, current } => serde_json::json!({
            "type": "frame_removed",
            "canvas_id": canvas_id,
            "frame_id": frame_id,
            "frame": current,
            "allow_network": allow_network,
        }),
    }
}

/// GET /api/canvas — list all active canvases.
pub async fn handle_canvas_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    let ids: Vec<String> = state
        .canvas_store
        .list_all(None)
        .await
        .into_iter()
        .filter(|info| info.content_type.is_some())
        .map(|info| info.canvas_id)
        .collect();
    Json(serde_json::json!({ "canvases": ids })).into_response()
}

/// GET /api/canvas/:id — get current canvas content.
pub async fn handle_canvas_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    state.canvas_store.ensure_loaded(&id).await;
    match state.canvas_store.snapshot(&id) {
        Some(frame) => Json(serde_json::json!({
            "canvas_id": id,
            "frame": frame,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("Canvas '{}' not found", id) })),
        )
            .into_response(),
    }
}

/// GET /api/canvas/:id/history — the canvas's frame history, oldest first:
/// each frame's id, content type, time, size and a short preview, without
/// its content (`GET /api/canvas/:id/frames/:frame_id` returns one frame).
pub async fn handle_canvas_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    let history = state.canvas_store.history_meta(&id).await;
    Json(serde_json::json!({
        "canvas_id": id,
        "frames": history,
    }))
    .into_response()
}

/// GET /api/canvas/:id/frames/:frame_id — one frame of the canvas history.
pub async fn handle_canvas_frame(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, frame_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    match state.canvas_store.frame(&id, &frame_id).await {
        Some(frame) => Json(serde_json::json!({
            "canvas_id": id,
            "frame": frame,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("Frame '{frame_id}' of canvas '{id}' not found")
            })),
        )
            .into_response(),
    }
}

/// DELETE /api/canvas/:id/frames/:frame_id — remove one frame. The frame
/// before it becomes current when it was the current one.
pub async fn handle_canvas_frame_remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, frame_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    match state.canvas_store.remove_frame(&id, &frame_id).await {
        Some(removed) => Json(serde_json::json!({
            "canvas_id": id,
            "frame_id": frame_id,
            "status": "removed",
            "current_frame_id": removed.current.map(|frame| frame.frame_id),
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("Frame '{frame_id}' of canvas '{id}' not found")
            })),
        )
            .into_response(),
    }
}

/// POST /api/canvas/:id — push content to a canvas.
pub async fn handle_canvas_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CanvasPostBody>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    let content_type = body.content_type.as_deref().unwrap_or("html");

    // Validate content_type against allowed set (prevent injecting "eval" frames via REST).
    if !zeroclaw_runtime::tools::ALLOWED_CONTENT_TYPES.contains(&content_type) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!(
                    "Invalid content_type '{}'. Allowed: {:?}",
                    content_type,
                    zeroclaw_runtime::tools::ALLOWED_CONTENT_TYPES
                )
            })),
        )
            .into_response();
    }

    // Enforce content size limit (same as tool-side validation).
    if body.content.len() > zeroclaw_runtime::tools::MAX_CONTENT_SIZE {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({
                "error": format!(
                    "Content exceeds maximum size of {} bytes",
                    zeroclaw_runtime::tools::MAX_CONTENT_SIZE
                )
            })),
        )
            .into_response();
    }

    match state.canvas_store.render(&id, content_type, &body.content) {
        Some(frame) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "canvas_id": id,
                "frame": frame,
            })),
        )
            .into_response(),
        None => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "error": "Maximum canvas count reached. Clear unused canvases first."
            })),
        )
            .into_response(),
    }
}

/// DELETE /api/canvas/:id — clear a canvas.
pub async fn handle_canvas_clear(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    state.canvas_store.clear(&id);
    Json(serde_json::json!({
        "canvas_id": id,
        "status": "cleared",
    }))
    .into_response()
}

/// WS /ws/canvas/:id — real-time canvas updates.
pub async fn handle_ws_canvas(
    State(state): State<AppState>,
    dashboard: Option<axum::Extension<std::sync::Arc<crate::dashboard_session::DashboardAuth>>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let mut session_watch = None;
    // Auth check (same pattern as ws::handle_ws_chat)
    if state.pairing.require_pairing() {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|auth| auth.strip_prefix("Bearer "))
            .or_else(|| {
                // Fallback: check query params in the upgrade request URI
                headers
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|protos| {
                        protos
                            .split(',')
                            .map(|p| p.trim())
                            .find_map(|p| p.strip_prefix("bearer."))
                    })
            })
            .unwrap_or("");

        // A signed-in administrator session presents no token; the feed
        // ends when the session stops admitting it.
        let session = if token.is_empty() {
            crate::dashboard_session::operator_session(
                dashboard.as_ref().map(|axum::Extension(auth)| auth),
                &state,
            )
        } else {
            crate::dashboard_session::OperatorSession::Absent
        };
        match session {
            crate::dashboard_session::OperatorSession::Admitted(watch) => session_watch = watch,
            crate::dashboard_session::OperatorSession::Denied(denied) => return denied,
            crate::dashboard_session::OperatorSession::Absent => {
                if !state.pairing.is_authenticated(token) {
                    return (
                        StatusCode::UNAUTHORIZED,
                        "Unauthorized — provide Authorization header or Sec-WebSocket-Protocol bearer",
                    )
                        .into_response();
                }
            }
        }
    }

    // Echo Sec-WebSocket-Protocol if the client requests our sub-protocol
    // (browsers reject the upgrade if a requested protocol isn't echoed back).
    const WS_CANVAS_PROTOCOL: &str = "zeroclaw.v1";
    let ws = if headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|protos| protos.split(',').any(|p| p.trim() == WS_CANVAS_PROTOCOL))
    {
        ws.protocols([WS_CANVAS_PROTOCOL])
    } else {
        ws
    };

    ws.on_upgrade(move |socket| handle_canvas_socket(socket, state, id, session_watch))
        .into_response()
}

fn canvas_allow_network(state: &AppState) -> bool {
    state.config.read().canvas.allow_network
}

async fn handle_canvas_socket(
    socket: WebSocket,
    state: AppState,
    canvas_id: String,
    mut session_watch: Option<crate::dashboard_session::SessionWatch>,
) {
    let (mut sender, mut receiver) = socket.split();

    // Initial frames share the live feed's cancellation path so a stalled
    // first send cannot hold the session watch after sign-out or reload.
    let forward = async {
        // A canvas kept on disk shows its latest frame after a restart.
        state.canvas_store.ensure_loaded(&canvas_id).await;
        // Subscribe to canvas updates
        let mut rx = match state.canvas_store.subscribe(&canvas_id) {
            Some(rx) => rx,
            None => {
                let msg = serde_json::json!({
                    "type": "error",
                    "error": "Maximum canvas count reached",
                });
                let _ = sender.send(Message::Text(msg.to_string().into())).await;
                return;
            }
        };

        // Send current state immediately if available
        if let Some(frame) = state.canvas_store.snapshot(&canvas_id) {
            let msg = serde_json::json!({
                "type": "frame",
                "canvas_id": canvas_id,
                "frame": frame,
                "allow_network": canvas_allow_network(&state),
            });
            let _ = sender.send(Message::Text(msg.to_string().into())).await;
        }

        // Send a connected acknowledgement
        let ack = serde_json::json!({
            "type": "connected",
            "canvas_id": canvas_id,
        });
        let _ = sender.send(Message::Text(ack.to_string().into())).await;

        // Forward broadcast updates to the WebSocket. It never completes on its
        // own: once the feed ends the socket stays open until the client leaves.
        let canvas_id_clone = canvas_id.clone();
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let msg = event_message(&canvas_id_clone, event, canvas_allow_network(&state));
                    if sender
                        .send(Message::Text(msg.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // Client fell behind — notify and continue rather than disconnecting.
                    let msg = serde_json::json!({
                        "type": "lagged",
                        "canvas_id": canvas_id_clone,
                        "missed_frames": n,
                    });
                    let _ = sender.send(Message::Text(msg.to_string().into())).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        std::future::pending::<()>().await;
    };

    // Read loop: we mostly ignore incoming messages but handle close/ping
    let read_loop = async {
        while let Some(msg) = receiver.next().await {
            match msg {
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {} // Ignore all other messages (pings are handled by axum)
            }
        }
    };
    // A dashboard session that ends, or loses its access, ends the feed with
    // the session's close code.
    let lost = tokio::select! {
        biased;
        code = crate::dashboard_session::session_lost(&mut session_watch, &state) => Some(code),
        () = read_loop => None,
        () = forward => None,
    };
    if let Some(code) = lost {
        crate::ws::close_with(&mut sender, &mut receiver, code, "dashboard session ended").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroclaw_runtime::tools::{CanvasEvent, CanvasStore};
    use zeroclaw_tools::canvas::CanvasRequestKind;

    fn result_body(request_id: &str, payload: Option<&str>) -> CanvasResultBody {
        CanvasResultBody {
            request_id: request_id.into(),
            payload: payload.map(str::to_string),
            error: None,
            area: None,
        }
    }

    async fn post_result(state: &AppState, id: &str, body: CanvasResultBody) -> StatusCode {
        handle_canvas_result(
            State(state.clone()),
            HeaderMap::new(),
            Path(id.into()),
            Json(body),
        )
        .await
        .into_response()
        .status()
    }

    #[tokio::test]
    async fn result_endpoint_resolves_once_then_conflicts() {
        let state = crate::api::tests::test_state(zeroclaw_config::schema::Config::default());
        let store: CanvasStore = state.canvas_store.clone();
        store.render("c", "html", "<p>x</p>");
        let _viewer = store.subscribe("c").unwrap();
        let request = store
            .request("c", CanvasRequestKind::Eval, Some("1".into()))
            .unwrap();
        let id = request.request_id().to_string();

        assert_eq!(
            post_result(&state, "other", result_body(&id, Some("1"))).await,
            StatusCode::CONFLICT
        );
        assert_eq!(
            post_result(&state, "c", result_body(&id, Some("1"))).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            post_result(&state, "c", result_body(&id, Some("2"))).await,
            StatusCode::CONFLICT
        );
        let answer = request.wait(std::time::Duration::from_secs(1)).await;
        assert!(matches!(
            answer,
            Some(Ok(zeroclaw_tools::canvas::CanvasResponse::Text(text))) if text == "1"
        ));
    }

    #[tokio::test]
    async fn result_endpoint_rejects_malformed_screenshot() {
        let state = crate::api::tests::test_state(zeroclaw_config::schema::Config::default());
        let store = state.canvas_store.clone();
        store.render("c", "html", "<p>x</p>");
        let _viewer = store.subscribe("c").unwrap();
        let request = store
            .request("c", CanvasRequestKind::Screenshot, None)
            .unwrap();
        let id = request.request_id().to_string();
        assert_eq!(
            post_result(&state, "c", result_body(&id, Some("not-an-image"))).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn result_body_takes_an_optional_screenshot_area() {
        let parse = |body: serde_json::Value| serde_json::from_value::<CanvasResultBody>(body);
        let plain = parse(serde_json::json!({"request_id": "r", "payload": "1"})).unwrap();
        assert_eq!(plain.area, None);
        let shot = parse(serde_json::json!({"request_id": "r", "payload": "x",
            "area": {"region": [307, 484, 632, 632], "page": [1246, 1600]}}))
        .unwrap();
        assert_eq!(shot.area.unwrap().region, [307, 484, 632, 632]);
        assert!(
            parse(serde_json::json!({"request_id": "r",
                "area": {"region": [-1, 0, 5, 5], "page": [10, 10]}}))
            .is_err()
        );
    }

    #[test]
    fn control_events_serialize_as_control_messages() {
        let store = CanvasStore::new();
        store.render("c", "html", "x");
        let mut rx = store.subscribe("c").unwrap();
        let request = store
            .request("c", CanvasRequestKind::Eval, Some("document.title".into()))
            .unwrap();
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, CanvasEvent::Control(_)));
        let msg = event_message("c", event, false);
        assert_eq!(msg["type"], "control");
        assert_eq!(msg["canvas_id"], "c");
        assert_eq!(msg["request"]["kind"], "eval");
        assert_eq!(msg["request"]["expression"], "document.title");
        assert_eq!(msg["request"]["request_id"], request.request_id());

        store.render("c", "svg", "<svg/>");
        let msg = event_message("c", rx.try_recv().unwrap(), true);
        assert_eq!(msg["type"], "frame");
        assert_eq!(msg["frame"]["content_type"], "svg");
        assert_eq!(msg["allow_network"], true);
    }

    #[tokio::test]
    async fn removed_frames_serialize_with_the_frame_now_current() {
        let store = CanvasStore::new();
        let first = store.render("c", "html", "a").unwrap();
        let second = store.render("c", "html", "b").unwrap();
        let mut rx = store.subscribe("c").unwrap();
        store.remove_frame("c", &second.frame_id).await.unwrap();
        let msg = event_message("c", rx.try_recv().unwrap(), false);
        assert_eq!(msg["type"], "frame_removed");
        assert_eq!(msg["frame_id"], second.frame_id);
        assert_eq!(msg["frame"]["frame_id"], first.frame_id);

        store.remove_frame("c", &first.frame_id).await.unwrap();
        let msg = event_message("c", rx.try_recv().unwrap(), false);
        assert!(msg["frame"].is_null());
    }
}
