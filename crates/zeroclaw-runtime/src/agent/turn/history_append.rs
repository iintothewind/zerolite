//! History append for one tool round: the assistant message plus per-call
//! `role=tool` messages (native) or a `[Tool results]` user message (prompt
//! mode).
//!
//! Attachments ride the carrier grammar from `zeroclaw_api::tool_carrier` at
//! a fixed position the parsers reach without scanning body text: a sibling
//! `attachments` array in each native envelope (always present, `[]` for
//! none) and a `[Tool attachments: N]` count line plus N marker lines in the
//! prompt-mode carrier (N aggregated across the round's tools).
//!
//! ZeroLite (prompt-cache-prefix R9): of the images tools produce, only one
//! `image_info` was asked to show is such an attachment, and only when the
//! model can see it. It stays in the result in every later request, until
//! the context trim drops the round. Any other tool's image is written into
//! the result text as a path, for the model to look at when it needs to.
//! What a round says is decided here once, so a later request never changes
//! it.

use std::collections::HashSet;

use zeroclaw_api::media::{MarkerKind, RenderedMarker};
use zeroclaw_api::tool_carrier::{render_native_attachments, render_prompt_tool_carrier};
use zeroclaw_providers::{ChatMessage, ToolCall};

use super::results_collect::ToolRoundResult;

const IMAGE_INFO: &str = "image_info";
const INSPECT_IMAGE: &str = "inspect_image";

/// How the model of this round can look at an image a tool produced.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ToolImageView {
    /// The model sees images, so what `image_info` read is shown to it.
    pub(crate) model_sees_images: bool,
    pub(crate) image_info: bool,
    pub(crate) inspect_image: bool,
}

impl ToolImageView {
    /// `tool_names` holds the lowercase names of the tools the model has.
    pub(crate) fn for_request(tool_names: &HashSet<String>, model_sees_images: bool) -> Self {
        Self {
            model_sees_images,
            image_info: tool_names.contains(IMAGE_INFO),
            inspect_image: tool_names.contains(INSPECT_IMAGE),
        }
    }

    /// Whether `marker` stays an attachment of `result`. Everything but an
    /// image does.
    fn carries(self, result: &ToolRoundResult, marker: &RenderedMarker) -> bool {
        marker.kind != MarkerKind::Image
            || (self.model_sees_images && result.tool_name == IMAGE_INFO)
    }

    /// What follows the path of an image the model is not shown.
    fn hint(self) -> &'static str {
        // A model without vision gets nothing from image_info.
        if self.image_info && (self.model_sees_images || !self.inspect_image) {
            " (not shown here; call image_info with this path to look at it)"
        } else if self.inspect_image {
            " (not shown here; call inspect_image with this path and a question to look at it)"
        } else {
            " (not shown here)"
        }
    }
}

pub(crate) fn append_tool_round_to_history(
    history: &mut Vec<ChatMessage>,
    assistant_history_content: String,
    native_tool_calls: &[ToolCall],
    individual_results: &[ToolRoundResult],
    tool_results: &str,
    use_native_tools: bool,
    view: ToolImageView,
) {
    history.push(ChatMessage::assistant(assistant_history_content));
    if native_tool_calls.is_empty() {
        let all_results_have_ids = use_native_tools
            && !individual_results.is_empty()
            && individual_results
                .iter()
                .all(|result| result.tool_call_id.is_some());
        if all_results_have_ids {
            for result in individual_results {
                history.push(ChatMessage::tool(native_tool_carrier(
                    result.tool_call_id.as_deref(),
                    result,
                    view,
                )));
            }
        } else {
            let round_attachments: Vec<_> = individual_results
                .iter()
                .flat_map(|result| carried_attachments(result, view))
                .collect();
            history.push(ChatMessage::user(render_prompt_tool_carrier(
                &with_image_references(tool_results, individual_results, view),
                &round_attachments,
            )));
        }
    } else {
        // `zip` would drop trailing results on any length divergence,
        // leaving a native tool_use id with no matching tool_result.
        // Pair on each result's own id instead.
        for (idx, result) in individual_results.iter().enumerate() {
            let resolved_id = result
                .tool_call_id
                .clone()
                .or_else(|| native_tool_calls.get(idx).map(|call| call.id.clone()));
            history.push(ChatMessage::tool(native_tool_carrier(
                resolved_id.as_deref(),
                result,
                view,
            )));
        }
    }
}

/// Serialize one native tool-result envelope with its attachments sibling.
/// `content` stays the verbatim result text; the array is always present so
/// a reader can tell a zero-attachment carrier from a legacy one.
fn native_tool_carrier(
    tool_call_id: Option<&str>,
    result: &ToolRoundResult,
    view: ToolImageView,
) -> String {
    let tool_msg = serde_json::json!({
        "tool_call_id": tool_call_id,
        "content": with_image_references(&result.output, std::slice::from_ref(result), view),
        "attachments": render_native_attachments(&carried_attachments(result, view)),
    });
    tool_msg.to_string()
}

/// What the tool declared that rides the carrier.
fn carried_attachments(result: &ToolRoundResult, view: ToolImageView) -> Vec<RenderedMarker> {
    result
        .attachments
        .iter()
        .filter(|marker| view.carries(result, marker))
        .cloned()
        .collect()
}

/// The result text, followed by one line for each image that does not ride
/// the carrier. The line names the file; an image returned as inline data has
/// no file to name and is only counted.
fn with_image_references(text: &str, results: &[ToolRoundResult], view: ToolImageView) -> String {
    let mut out = text.to_string();
    for result in results {
        for marker in &result.attachments {
            if view.carries(result, marker) {
                continue;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if result.tool_name == IMAGE_INFO {
                // The result already names the file.
                out.push_str("The current model cannot see images, so the picture is not shown.");
                if view.inspect_image {
                    out.push_str(" Call inspect_image with the path and a question about it.");
                }
            } else if marker.target.starts_with("data:") {
                out.push_str("Image produced as inline data; it is not shown here.");
            } else {
                out.push_str("Image file: ");
                out.push_str(&marker.target);
                out.push_str(view.hint());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: ToolImageView = ToolImageView {
        model_sees_images: true,
        image_info: true,
        inspect_image: true,
    };

    fn image(target: &str) -> RenderedMarker {
        RenderedMarker {
            target: target.to_string(),
            kind: MarkerKind::Image,
        }
    }

    fn result(id: Option<&str>, output: &str, attachments: Vec<RenderedMarker>) -> ToolRoundResult {
        ToolRoundResult {
            tool_call_id: id.map(str::to_string),
            tool_name: "shot".to_string(),
            output: output.to_string(),
            attachments,
        }
    }

    #[test]
    fn native_carrier_writes_attachments_sibling_always_present() {
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[result(
                Some("call-1"),
                "File: /tmp/shot.png",
                vec![image("/tmp/shot.png")],
            )],
            "ignored in native mode",
            true,
            VIEW,
        );

        assert_eq!(history.len(), 2);
        assert_eq!(history[1].role, "tool");
        let value: serde_json::Value = serde_json::from_str(&history[1].content).unwrap();
        assert_eq!(value["tool_call_id"], "call-1");
        assert_eq!(
            value["content"],
            "File: /tmp/shot.png\nImage file: /tmp/shot.png (not shown here; call image_info with this path to look at it)"
        );
        assert_eq!(
            value["attachments"],
            serde_json::json!([]),
            "a tool image is a path in the text, never a declared attachment"
        );
    }

    fn image_info_round(native: bool, view: ToolImageView) -> String {
        let mut shown = result(
            Some("call-1"),
            "File: /w/a.png",
            vec![image("/tmp/copy.png")],
        );
        shown.tool_name = "image_info".to_string();
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[shown],
            "File: /w/a.png",
            native,
            view,
        );
        history.remove(1).content
    }

    #[test]
    fn an_image_info_picture_rides_the_carrier() {
        for native in [true, false] {
            let content = image_info_round(native, VIEW);
            let parts = zeroclaw_api::tool_carrier::classify(
                if native { "tool" } else { "user" },
                &content,
            )
            .expect("a carrier");
            assert_eq!(parts.attachments, vec![image("/tmp/copy.png")]);
            assert_eq!(parts.text, "File: /w/a.png");
        }
    }

    #[test]
    fn a_model_without_vision_is_told_the_picture_is_not_shown() {
        for inspect_image in [true, false] {
            for native in [true, false] {
                let content = image_info_round(
                    native,
                    ToolImageView {
                        model_sees_images: false,
                        inspect_image,
                        ..VIEW
                    },
                );
                assert!(!content.contains("/tmp/copy.png"));
                assert!(content.contains("cannot see images"));
                assert_eq!(content.contains("inspect_image"), inspect_image);
            }
        }
    }

    #[test]
    fn the_path_line_names_a_tool_the_model_has() {
        let hint = |tools: &[&str], model_sees_images: bool| {
            let names = tools.iter().map(|name| name.to_string()).collect();
            ToolImageView::for_request(&names, model_sees_images).hint()
        };
        let both = ["image_info", "inspect_image"];
        assert!(hint(&both, true).contains("call image_info"));
        assert!(hint(&["image_info"], true).contains("call image_info"));
        assert!(hint(&["inspect_image"], true).contains("call inspect_image"));
        assert!(hint(&both, false).contains("call inspect_image"));
        assert_eq!(hint(&["shell"], true), " (not shown here)");
    }

    #[test]
    fn a_document_attachment_still_rides_the_carrier() {
        let mut history = Vec::new();
        let document = RenderedMarker {
            target: "/tmp/report.pdf".to_string(),
            kind: MarkerKind::Document,
        };
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[result(
                Some("call-1"),
                "made both",
                vec![image("/tmp/shot.png"), document],
            )],
            "ignored in native mode",
            true,
            VIEW,
        );

        let parts = zeroclaw_api::tool_carrier::parse_native_tool_carrier(&history[1].content)
            .expect("a native carrier");
        assert_eq!(parts.attachments.len(), 1);
        assert_eq!(parts.attachments[0].kind, MarkerKind::Document);
        assert!(parts.text.contains("Image file: /tmp/shot.png"));
    }

    #[test]
    fn an_inline_image_is_counted_without_its_bytes() {
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[result(
                Some("call-1"),
                "rendered",
                vec![image("data:image/png;base64,AAAA")],
            )],
            "ignored in native mode",
            true,
            VIEW,
        );

        let value: serde_json::Value = serde_json::from_str(&history[1].content).unwrap();
        assert_eq!(
            value["content"],
            "rendered\nImage produced as inline data; it is not shown here."
        );
    }

    #[test]
    fn native_carrier_reports_empty_array_for_text_only_results() {
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[result(Some("call-1"), "plain output", Vec::new())],
            "ignored in native mode",
            true,
            VIEW,
        );

        let value: serde_json::Value = serde_json::from_str(&history[1].content).unwrap();
        assert_eq!(value["content"], "plain output");
        assert_eq!(
            value["attachments"],
            serde_json::json!([]),
            "the array key is always written so zero is distinguishable from legacy"
        );
    }

    #[test]
    fn prompt_carrier_aggregates_round_attachments_in_one_count_header() {
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[
                result(
                    None,
                    "<tool_result name=\"shot\">\nFile: /tmp/a.png\n</tool_result>",
                    vec![image("/tmp/a.png")],
                ),
                result(
                    None,
                    "<tool_result name=\"shell\">\nls\n</tool_result>",
                    Vec::new(),
                ),
            ],
            "<tool_result name=\"shot\">\nFile: /tmp/a.png\n</tool_result>\n<tool_result name=\"shell\">\nls\n</tool_result>\n",
            false,
            VIEW,
        );

        assert_eq!(history.len(), 2);
        assert_eq!(history[1].role, "user");
        let content = &history[1].content;
        assert!(content.starts_with("[Tool results]\n[Tool attachments: 0]\n"));
        assert!(!content.contains("[IMAGE:/tmp/a.png]"));
        assert!(content.ends_with(
            "Image file: /tmp/a.png (not shown here; call image_info with this path to look at it)"
        ));
        // Body keeps both outputs verbatim after the marker lines.
        assert!(content.contains("<tool_result name=\"shell\">\nls\n</tool_result>"));
        assert!(content.contains("<tool_result name=\"shot\">"));
    }

    #[test]
    fn prompt_carrier_zero_attachments_writes_zero_header() {
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &[],
            &[result(None, "text only", Vec::new())],
            "text only",
            false,
            VIEW,
        );

        let content = &history[1].content;
        assert_eq!(
            content.lines().take(2).collect::<Vec<_>>(),
            vec!["[Tool results]", "[Tool attachments: 0]"],
            "zero attachments still declare the count line"
        );
        assert!(content.ends_with("text only"));
    }

    #[test]
    fn id_fallback_pairs_result_with_native_call_id() {
        let calls = vec![ToolCall {
            id: "native-id-1".to_string(),
            name: "shell".to_string(),
            arguments: "{}".to_string(),
            extra_content: None,
        }];
        let mut history = Vec::new();
        append_tool_round_to_history(
            &mut history,
            "assistant text".to_string(),
            &calls,
            &[result(None, "output", Vec::new())],
            "unused",
            true,
            VIEW,
        );

        let value: serde_json::Value = serde_json::from_str(&history[1].content).unwrap();
        assert_eq!(value["tool_call_id"], "native-id-1");
    }
}
