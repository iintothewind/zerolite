//! Keeps the model's todo list in its context when the rows that hold it go.
//!
//! The list exists only as the arguments of the last `TodoWrite` call. A
//! trim and `/shake` remove the tool rounds of older turns, and that call
//! with them. The list is then put back as a note in front of a user
//! message, by the mechanism recalled memory uses: request context, repeated
//! with its message from then on, never in the history and never in a store.
//!
//! Nothing here is written by a model: the note is rendered from what the
//! call said. See `docs/design/todo-carry.md`.

use crate::agent::memory_overlay::MemoryOverlay;
use crate::agent::turn::{MemoryPreamble, MemoryPreambleRow};
use crate::tools::todo_write::{is_tracked_output, parse_entries};
use zeroclaw_api::plan::{PlanEntry, PlanStatus};
use zeroclaw_providers::{ChatMessage, ConversationMessage};

const TODO_TOOL: &str = "TodoWrite";
const OPEN_TAG: &str = "<todo_list>\n";
const CLOSE_TAG: &str = "\n</todo_list>\n\n";

/// Where a todo list was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TodoSource {
    /// A `TodoWrite` call, still in the history.
    Call,
    /// A note already in front of a user message.
    Note,
}

/// A todo list as the note that carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoList {
    pub(crate) note: String,
    /// Whether an item is still pending or in progress.
    pub(crate) open: bool,
    /// Part of what makes two lists equal: a call that was removed is not
    /// stood in for by an older note that happens to say the same.
    pub(crate) source: TodoSource,
}

impl TodoList {
    pub(crate) fn from_entries(entries: &[PlanEntry]) -> Self {
        let mut note = format!(
            "{OPEN_TAG}{}",
            crate::i18n::get_required_cli_string("todo-carry-note")
        );
        for entry in entries {
            let status = match entry.status {
                PlanStatus::Pending => "pending",
                PlanStatus::InProgress => "in_progress",
                PlanStatus::Completed => "completed",
            };
            // One line per item, whatever the item holds.
            let content = entry
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            note.push_str(&format!("\n- [{status}] {content}"));
        }
        if entries.is_empty() {
            note.push_str("\n- (empty)");
        }
        note.push_str(CLOSE_TAG);
        Self {
            note,
            open: entries
                .iter()
                .any(|entry| entry.status != PlanStatus::Completed),
            source: TodoSource::Call,
        }
    }

    /// The list a user message's preamble carries, word for word.
    fn from_preamble(preamble: &str) -> Option<Self> {
        let start = preamble.find(OPEN_TAG)?;
        let end = start + preamble[start..].find(CLOSE_TAG)? + CLOSE_TAG.len();
        let note = &preamble[start..end];
        Some(Self {
            note: note.to_string(),
            open: note.lines().any(|line| {
                line.starts_with("- [pending] ") || line.starts_with("- [in_progress] ")
            }),
            source: TodoSource::Note,
        })
    }
}

/// The note owed when the list is `current` and the context shows `visible`.
///
/// An older note with the same items does not settle a list a later call
/// wrote: what was said since stands between them, and the model does not
/// take the old note for the current state.
///
/// A finished list is not worth a note, unless an older one is still in
/// front of a message and claims open items.
pub(crate) fn owed<'a>(
    current: Option<&'a TodoList>,
    visible: Option<&TodoList>,
) -> Option<&'a str> {
    let current = current?;
    (visible != Some(current) && (current.open || visible.is_some_and(|list| list.open)))
        .then_some(current.note.as_str())
}

/// The newest list the durable `history` shows, sent with `overlay`.
pub(crate) fn latest(history: &[ConversationMessage], overlay: &MemoryOverlay) -> Option<TodoList> {
    history
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| match message {
            ConversationMessage::AssistantToolCalls { tool_calls, .. } => {
                let results = history[index + 1..]
                    .iter()
                    .map_while(|row| match row {
                        ConversationMessage::ToolResults(results) => Some(results),
                        _ => None,
                    })
                    .flatten()
                    .filter(|result| is_tracked_output(&result.content))
                    .map(|result| result.tool_call_id.as_str())
                    .collect::<Vec<_>>();
                tool_calls
                    .iter()
                    .rev()
                    .filter(|call| call.name == TODO_TOOL && results.contains(&call.id.as_str()))
                    .find_map(|call| from_arguments(&call.arguments))
            }
            ConversationMessage::Chat(chat) if chat.role == "user" => {
                overlay.preamble_at(index).and_then(TodoList::from_preamble)
            }
            ConversationMessage::Chat(chat) if chat.role == "assistant" => {
                let Some(ConversationMessage::Chat(next)) = history.get(index + 1) else {
                    return None;
                };
                from_prompt_round(chat, next)
            }
            _ => None,
        })
}

/// The newest list the turn loop's `history` shows. Its user messages hold
/// their preambles; `injected` says which ones and what they are.
pub(crate) fn latest_in_loop(
    history: &[ChatMessage],
    injected: &Option<MemoryPreamble>,
) -> Option<TodoList> {
    newest_in_loop(history, injected).map(|(_, list)| list)
}

/// [`latest_in_loop`], with the row the list is on.
fn newest_in_loop(
    history: &[ChatMessage],
    injected: &Option<MemoryPreamble>,
) -> Option<(usize, TodoList)> {
    history
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| {
            let list = match message.role.as_str() {
                "assistant" if message.content.contains(TODO_TOOL) => {
                    from_native_round(message, &history[index + 1..]).or_else(|| {
                        history
                            .get(index + 1)
                            .and_then(|next| from_prompt_round(message, next))
                    })
                }
                "user" => injected
                    .iter()
                    .flat_map(|memory| &memory.rows)
                    .find(|row| row.index == index)
                    .and_then(|row| TodoList::from_preamble(&row.preamble)),
                _ => None,
            };
            list.map(|list| (index, list))
        })
}

/// The note that asks the model to update its list: the list, and how many
/// tool calls `history` holds since it was last written or shown. `None`
/// while there are fewer than `after`, when every item is done, and always
/// when `after` is 0.
///
/// Counted, not kept: the note shows the list, so the count starts over
/// from it, and so it does from a list a trim put back.
pub fn reminder(
    history: &[ChatMessage],
    injected: &Option<MemoryPreamble>,
    after: u32,
) -> Option<String> {
    let (at, list) = newest_in_loop(history, injected)?;
    if after == 0 || !list.open {
        return None;
    }
    let rows = &history[at + 1..];
    let calls: usize = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.role == "assistant")
        .map(|(index, row)| calls_in_round(row, rows.get(index + 1)))
        .sum();
    (calls >= after as usize).then(|| {
        let text = crate::i18n::get_required_cli_string_with_args(
            "todo-remind-note",
            &[("calls", &calls.to_string())],
        );
        format!("{}{text}\n\n", list.note)
    })
}

/// How many tool calls an assistant row made, native or prompt-mode.
fn calls_in_round(assistant: &ChatMessage, next: Option<&ChatMessage>) -> usize {
    let native = serde_json::from_str::<serde_json::Value>(&assistant.content)
        .ok()
        .and_then(|row| row["tool_calls"].as_array().map(Vec::len));
    if let Some(calls) = native {
        return calls;
    }
    let answered = next.is_some_and(|next| {
        next.role == "user" && zeroclaw_api::tool_carrier::is_prompt_tool_carrier(&next.content)
    });
    if answered {
        zeroclaw_tool_call_parser::parse_tool_calls(&assistant.content)
            .1
            .len()
    } else {
        0
    }
}

fn from_arguments(arguments: &str) -> Option<TodoList> {
    let arguments = serde_json::from_str(arguments).ok()?;
    parse_entries(&arguments)
        .ok()
        .map(|entries| TodoList::from_entries(&entries))
}

/// A native tool round in the loop's rows: the calls are JSON in the
/// assistant row, one `tool` row per result after it.
fn from_native_round(assistant: &ChatMessage, after: &[ChatMessage]) -> Option<TodoList> {
    let row: serde_json::Value = serde_json::from_str(&assistant.content).ok()?;
    let mut tracked = Vec::new();
    for result in after.iter().take_while(|row| row.role == "tool") {
        let parsed = serde_json::from_str(&result.content).unwrap_or_default();
        let results = match parsed {
            serde_json::Value::Array(results) => results,
            one => vec![one],
        };
        for result in results {
            if result["content"].as_str().is_some_and(is_tracked_output)
                && let Some(id) = result["tool_call_id"].as_str()
            {
                tracked.push(id.to_string());
            }
        }
    }
    row["tool_calls"]
        .as_array()?
        .iter()
        .rev()
        .filter(|call| {
            call["name"] == TODO_TOOL
                && call["id"]
                    .as_str()
                    .is_some_and(|id| tracked.iter().any(|tracked| tracked == id))
        })
        .find_map(|call| from_arguments(call["arguments"].as_str()?))
}

/// A prompt-mode tool round: the calls are in the assistant's text and the
/// results in the `[Tool results]` message after it.
fn from_prompt_round(assistant: &ChatMessage, next: &ChatMessage) -> Option<TodoList> {
    if !assistant.content.contains(TODO_TOOL)
        || next.role != "user"
        || !zeroclaw_api::tool_carrier::is_prompt_tool_carrier(&next.content)
        || !is_tracked_output(&next.content)
    {
        return None;
    }
    let (_, calls) = zeroclaw_tool_call_parser::parse_tool_calls(&assistant.content);
    calls
        .iter()
        .rev()
        .filter(|call| call.name == TODO_TOOL)
        .find_map(|call| parse_entries(&call.arguments).ok())
        .map(|entries| TodoList::from_entries(&entries))
}

/// The note a request owes when it is built from `history` and no longer
/// from `previous`, the rows the conversation was last sent: what those
/// showed and these do not. `previous_rows` are the preambles on `previous`.
pub fn note_lost_between(
    previous: &[ChatMessage],
    previous_rows: Vec<MemoryPreambleRow>,
    history: &[ChatMessage],
) -> Option<String> {
    let before = latest_in_loop(
        previous,
        &Some(MemoryPreamble {
            rows: previous_rows,
            pending_note: None,
        }),
    );
    owed(before.as_ref(), latest_in_loop(history, &None).as_ref()).map(str::to_string)
}

/// After a trim inside the turn loop: when the list `before` showed is not
/// what `history` still shows, put it in front of the message that opens the
/// newest turn, which no trim removes. Returns that message's position and
/// the note, for a request already built from these rows.
pub(crate) fn keep_in_loop(
    before: Option<&TodoList>,
    injected: &mut Option<MemoryPreamble>,
    history: &mut [ChatMessage],
) -> Option<(usize, String)> {
    let visible = latest_in_loop(history, injected);
    let note = owed(before, visible.as_ref())?.to_string();
    let at = history
        .iter()
        .rposition(crate::agent::history_trim::is_turn_boundary)
        .filter(|&at| !crate::agent::history_trim::is_trim_breadcrumb(&history[at].content))?;
    crate::agent::turn::put_in_front_of_user_message(
        history,
        injected,
        at,
        note.clone(),
        Vec::new(),
    );
    Some((at, note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroclaw_providers::{ToolCall, ToolResultMessage};

    fn entries(items: &[(&str, &str)]) -> Vec<PlanEntry> {
        parse_entries(&arguments(items)).unwrap()
    }

    fn arguments(items: &[(&str, &str)]) -> serde_json::Value {
        serde_json::json!({
            "todos": items
                .iter()
                .map(|(status, content)| serde_json::json!({"status": status, "content": content}))
                .collect::<Vec<_>>()
        })
    }

    fn native_round(items: &[(&str, &str)], output: &str) -> Vec<ChatMessage> {
        vec![
            ChatMessage::assistant(
                serde_json::json!({
                    "content": "",
                    "tool_calls": [{
                        "id": "t1",
                        "name": TODO_TOOL,
                        "arguments": arguments(items).to_string(),
                    }]
                })
                .to_string(),
            ),
            ChatMessage::tool(
                serde_json::json!({"tool_call_id": "t1", "content": output}).to_string(),
            ),
        ]
    }

    #[test]
    fn a_note_reads_back_as_the_list_it_was_rendered_from() {
        let list = TodoList::from_entries(&entries(&[
            ("completed", "read"),
            ("in_progress", "fix\nthe  parser"),
        ]));
        assert!(list.open);
        assert!(
            list.note
                .contains("\n- [completed] read\n- [in_progress] fix the parser\n")
        );
        let sent = format!("recalled\n\n{}shake note\n\n", list.note);
        assert_eq!(
            TodoList::from_preamble(&sent),
            Some(TodoList {
                source: TodoSource::Note,
                ..list
            })
        );
        assert!(!TodoList::from_entries(&entries(&[("completed", "[pending] x")])).open);
    }

    #[test]
    fn a_note_is_owed_only_for_what_the_context_does_not_show() {
        let open = TodoList::from_entries(&entries(&[("pending", "a")]));
        let done = TodoList::from_entries(&entries(&[("completed", "a")]));
        let cleared = TodoList::from_entries(&[]);
        assert_eq!(owed(None, None), None);
        assert_eq!(owed(Some(&open), None), Some(open.note.as_str()));
        assert_eq!(owed(Some(&open), Some(&open)), None);
        assert_eq!(owed(Some(&done), None), None);
        // The call was removed; an older note says the same by chance.
        let older = TodoList {
            source: TodoSource::Note,
            ..open.clone()
        };
        assert_eq!(owed(Some(&open), Some(&older)), Some(open.note.as_str()));
        assert_eq!(owed(Some(&older), Some(&older)), None);
        // An older note still claims open items.
        assert_eq!(owed(Some(&done), Some(&open)), Some(done.note.as_str()));
        assert_eq!(
            owed(Some(&cleared), Some(&open)),
            Some(cleared.note.as_str())
        );
    }

    #[test]
    fn a_failed_call_is_not_the_list() {
        let mut history = native_round(&[("pending", "a")], "1 todos tracked (0 done)");
        history.extend(native_round(&[("pending", "b")], "Error: denied"));
        assert_eq!(
            latest_in_loop(&history, &None),
            Some(TodoList::from_entries(&entries(&[("pending", "a")])))
        );
    }

    #[test]
    fn a_prompt_mode_round_is_read() {
        let call = format!(
            "<tool_call>\n{}\n</tool_call>",
            serde_json::json!({"name": TODO_TOOL, "arguments": arguments(&[("pending", "a")])})
        );
        let history = [
            ChatMessage::assistant(call),
            ChatMessage::user("[Tool results]\n1 todos tracked (0 done)"),
        ];
        let expected = TodoList::from_entries(&entries(&[("pending", "a")]));
        assert_eq!(latest_in_loop(&history, &None), Some(expected.clone()));
        let durable = history.map(ConversationMessage::Chat);
        assert_eq!(latest(&durable, &MemoryOverlay::default()), Some(expected));
    }

    #[test]
    fn the_durable_history_shows_its_newest_call() {
        let history = vec![
            ConversationMessage::Chat(ChatMessage::user("go")),
            ConversationMessage::AssistantToolCalls {
                text: None,
                tool_calls: vec![ToolCall {
                    id: "t1".into(),
                    name: TODO_TOOL.into(),
                    arguments: arguments(&[("pending", "a")]).to_string(),
                    extra_content: None,
                }],
                reasoning_content: None,
            },
            ConversationMessage::ToolResults(vec![ToolResultMessage {
                attachments: Vec::new(),
                tool_call_id: "t1".into(),
                content: "1 todos tracked (0 done)".into(),
                tool_name: TODO_TOOL.into(),
            }]),
        ];
        let list = latest(&history, &MemoryOverlay::default()).unwrap();
        assert_eq!(list.source, TodoSource::Call);
        assert!(list.note.contains("- [pending] a"));
    }

    #[test]
    fn a_reminder_counts_the_calls_since_the_list_was_written_or_shown() {
        let probe = |calls: usize| {
            let calls: Vec<_> = (0..calls)
                .map(|id| serde_json::json!({"id": id.to_string(), "name": "x", "arguments": "{}"}))
                .collect();
            ChatMessage::assistant(
                serde_json::json!({"content": "", "tool_calls": calls}).to_string(),
            )
        };
        let mut history = vec![ChatMessage::user("one"), probe(5)];
        assert_eq!(reminder(&history, &None, 1), None, "no list");
        history.extend(native_round(
            &[("pending", "a")],
            "1 todos tracked (0 done)",
        ));
        history.extend([probe(2), ChatMessage::assistant("answer")]);
        assert_eq!(reminder(&history, &None, 3), None);
        // One round of two calls and one prompt-mode call: calls, not rounds.
        history.push(ChatMessage::assistant(format!(
            "<tool_call>\n{}\n</tool_call>",
            serde_json::json!({"name": "x", "arguments": {}})
        )));
        history.push(ChatMessage::user("[Tool results]\nok"));
        let note = reminder(&history, &None, 3).unwrap();
        let list = TodoList::from_entries(&entries(&[("pending", "a")]));
        assert!(note.starts_with(&list.note), "{note}");
        assert!(note[list.note.len()..].contains('3'), "{note}");
        assert_eq!(reminder(&history, &None, 0), None, "switched off");

        // Once shown, the count starts over.
        history.push(ChatMessage::user("two"));
        let at = history.len() - 1;
        let mut injected = None;
        crate::agent::turn::put_in_front_of_user_message(
            &mut history,
            &mut injected,
            at,
            note,
            Vec::new(),
        );
        history.push(probe(2));
        assert_eq!(reminder(&history, &injected, 3), None);
        history.push(probe(1));
        assert!(reminder(&history, &injected, 3).is_some());

        history.extend(native_round(
            &[("completed", "a")],
            "1 todos tracked (1 done)",
        ));
        history.push(probe(9));
        assert_eq!(reminder(&history, &injected, 3), None, "all done");
    }

    #[test]
    fn a_list_lost_in_the_loop_goes_in_front_of_the_newest_turn() {
        let mut history = vec![ChatMessage::user("one")];
        history.extend(native_round(
            &[("pending", "a")],
            "1 todos tracked (0 done)",
        ));
        history.push(ChatMessage::assistant("answer"));
        history.push(ChatMessage::user("two"));
        let mut injected = None;
        let before = latest_in_loop(&history, &injected);

        // Still there: nothing to do.
        assert_eq!(
            keep_in_loop(before.as_ref(), &mut injected, &mut history),
            None
        );

        history.drain(1..3);
        let (at, note) = keep_in_loop(before.as_ref(), &mut injected, &mut history).unwrap();
        assert_eq!(history[at].content, format!("{note}two"));
        let carried = latest_in_loop(&history, &injected);
        assert_eq!(carried.as_ref().map(|list| &list.note), Some(&note));
        assert_eq!(
            keep_in_loop(carried.as_ref(), &mut injected, &mut history),
            None
        );
    }
}
