//! Shared fixtures for tests that stand up a local OpenAI-compatible server.
//!
//! The turn engine streams whenever the provider can, sink or no sink, so a
//! fixture that scripts non-streaming chat-completion bodies must also answer
//! `"stream": true` requests with the equivalent SSE stream.

use serde_json::{Value, json};

/// Whether a chat-completions request body asks for a streamed reply.
pub(crate) fn is_stream_request(body: &Value) -> bool {
    body.get("stream").and_then(Value::as_bool) == Some(true)
}

/// Re-encode a non-streaming chat-completion body as the SSE stream an
/// OpenAI-compatible server sends for the same reply: one chunk carrying each
/// choice's message as its delta, a choice-less usage chunk when the body
/// reports usage, then `[DONE]`. Returns `None` for a body without `choices`
/// (an error payload), which a fixture serves unchanged.
pub(crate) fn chat_completion_sse(completion: &Value) -> Option<String> {
    let choices = completion.get("choices")?.as_array()?;
    let chunk_choices: Vec<Value> = choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let mut delta = choice.get("message").cloned().unwrap_or_else(|| json!({}));
            let has_tool_calls = match delta.get_mut("tool_calls").and_then(Value::as_array_mut) {
                Some(calls) => {
                    for (call_index, call) in calls.iter_mut().enumerate() {
                        call["index"] = json!(call_index);
                    }
                    !calls.is_empty()
                }
                None => false,
            };
            let finish_reason = choice
                .get("finish_reason")
                .filter(|reason| !reason.is_null())
                .cloned()
                .unwrap_or_else(|| json!(if has_tool_calls { "tool_calls" } else { "stop" }));
            json!({"index": index, "delta": delta, "finish_reason": finish_reason})
        })
        .collect();
    let mut sse = format!("data: {}\n\n", json!({ "choices": chunk_choices }));
    if let Some(usage) = completion.get("usage").filter(|usage| !usage.is_null()) {
        sse.push_str(&format!(
            "data: {}\n\n",
            json!({ "choices": [], "usage": usage })
        ));
    }
    sse.push_str("data: [DONE]\n\n");
    Some(sse)
}

/// The axum reply a fixture serves for `completion`: the SSE stream when
/// `request` asked for one, else the plain JSON body.
pub(crate) fn chat_completion_response(
    request: &Value,
    completion: Value,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    match is_stream_request(request)
        .then(|| chat_completion_sse(&completion))
        .flatten()
    {
        Some(sse) => (
            axum::http::StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            sse,
        )
            .into_response(),
        None => axum::Json(completion).into_response(),
    }
}
