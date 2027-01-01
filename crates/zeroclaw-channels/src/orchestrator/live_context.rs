//! What a channel conversation was last sent, kept between its turns.
//!
//! A provider's prompt cache is a prefix cache: a request is served from it
//! only as far as it repeats the previous request byte for byte
//! (`docs/design/prompt-cache-prefix.md`). A channel conversation's
//! transcript cannot rebuild that request. The transcript holds what was
//! said; what was sent also had the turn context and the recalled memory in
//! front of each user message, the tool rounds in place, and the model's
//! reply as it wrote it.
//!
//! So a conversation keeps, in memory, the rows its last completed turn left
//! with the provider ([`LiveContext`]), and the next turn's request is those
//! rows plus whatever the transcript gained since. Each row is kept in both
//! forms: as it was sent, and as the transcript rows it stands for. The
//! transcript form is how the kept rows are checked against the transcript
//! before they are used, and what a trim writes back.
//!
//! The transcript stays the authority. Kept rows that no longer line up with
//! it (another writer rewrote it, the conversation was started over, two
//! turns ran at once) are dropped, and the turn builds its request from the
//! transcript as a conversation's first turn does. That costs one cache
//! miss. Everything here is lost on restart.

use zeroclaw_providers::ChatMessage;
use zeroclaw_runtime::agent::conversation_context::KeptContext;
use zeroclaw_runtime::agent::loop_::{MemoryPreamble, MemoryPreambleRow};

/// One provider-facing row and the transcript rows it stands for.
#[derive(Clone, Debug)]
pub(super) struct LiveRow {
    /// The row as the provider was sent it.
    pub(super) sent: ChatMessage,
    /// The transcript rows this row carries, in order. Empty for a row the
    /// transcript never held (a tool round that is not kept, a prompt the
    /// loop wrote for itself). More than one when rows were merged into it.
    pub(super) transcript: Vec<ChatMessage>,
}

impl LiveRow {
    fn of(row: ChatMessage) -> Self {
        Self {
            transcript: vec![row.clone()],
            sent: row,
        }
    }
}

/// The rows a conversation's last completed turn left with the provider,
/// system prompt excluded: each turn renders its own.
#[derive(Clone, Default)]
pub(super) struct LiveContext {
    pub(super) rows: Vec<LiveRow>,
    /// The recalled-memory preambles on `rows`, by position in `rows`.
    pub(super) memory: Vec<MemoryPreambleRow>,
}

impl KeptContext for LiveContext {
    fn size_bytes(&self) -> usize {
        let message = |m: &ChatMessage| m.role.len() + m.content.len();
        self.rows
            .iter()
            .map(|row| message(&row.sent) + row.transcript.iter().map(message).sum::<usize>())
            .sum()
    }
}

fn same(a: &ChatMessage, b: &ChatMessage) -> bool {
    a.role == b.role && a.content == b.content
}

/// The transcript rows `rows` stand for, in order.
pub(super) fn transcript_view(rows: &[LiveRow]) -> Vec<ChatMessage> {
    rows.iter()
        .flat_map(|row| row.transcript.iter().cloned())
        .collect()
}

/// How many leading rows of `transcript` the end of `view` accounts for:
/// the longest end of `view` that is a start of `transcript`. The transcript
/// cache is bounded and drops from its front, so only the end of `view` can
/// still be in it.
fn overlap(view: &[ChatMessage], transcript: &[ChatMessage]) -> usize {
    let most = view.len().min(transcript.len());
    (1..=most)
        .rev()
        .find(|&n| {
            view[view.len() - n..]
                .iter()
                .zip(&transcript[..n])
                .all(|(a, b)| same(a, b))
        })
        .unwrap_or(0)
}

/// Group `turns` the way [`super::normalize_cached_channel_turns`] folds
/// them: one group per row it yields, holding the indices of the turns that
/// went into that row. A turn the fold drops joins the group before it, so
/// every turn is accounted for. The fold reads only roles and whether a
/// content is empty, so it is run on that much of each turn.
fn fold_groups(turns: &[ChatMessage]) -> Vec<Vec<usize>> {
    let skeleton = |turn: &ChatMessage| ChatMessage {
        role: turn.role.clone(),
        content: if turn.content.is_empty() {
            String::new()
        } else {
            "x".into()
        },
        reasoning_content: None,
    };
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut leading: Vec<usize> = Vec::new();
    let mut folded = 0usize;
    let mut seen: Vec<ChatMessage> = Vec::with_capacity(turns.len());
    for (index, turn) in turns.iter().enumerate() {
        seen.push(skeleton(turn));
        let now = super::normalize_cached_channel_turns(seen.clone()).len();
        if now > folded {
            let mut group = std::mem::take(&mut leading);
            group.push(index);
            groups.push(group);
        } else if let Some(last) = groups.last_mut() {
            last.push(index);
        } else {
            leading.push(index);
        }
        folded = now;
    }
    groups
}

/// `turns` as provider-ready rows ([`super::provider_ready_cached_turns`]),
/// each with the transcript rows that went into it. `None` when the rows it
/// yields cannot be matched to their turns; the caller then sends them
/// without keeping them.
fn rows_from_transcript(turns: &[ChatMessage]) -> Option<Vec<LiveRow>> {
    let groups = fold_groups(turns);
    let ready = super::provider_ready_cached_turns(turns.to_vec());
    if ready.len() != groups.len() {
        return None;
    }
    Some(
        ready
            .into_iter()
            .zip(groups)
            .map(|(sent, group)| LiveRow {
                sent,
                transcript: group
                    .into_iter()
                    .map(|index| turns[index].clone())
                    .collect(),
            })
            .collect(),
    )
}

/// The rows of one turn's request, and how they came about.
pub(super) struct TurnRows {
    /// Every row after the system prompt, the turn's own message last.
    pub(super) rows: Vec<LiveRow>,
    /// The memory preambles the rows carry, by position in the request
    /// (system prompt at 0), for the tool loop.
    pub(super) memory: Option<MemoryPreamble>,
    /// Whether the rows continue what the conversation was last sent.
    pub(super) resumed: bool,
    /// False when the rows could not be matched to the transcript: they are
    /// sent, and nothing is kept from this turn.
    pub(super) keepable: bool,
}

/// The rows for a turn whose message was just appended to `transcript`.
///
/// With kept rows that still line up with the transcript, the request
/// continues them: the kept rows as they were sent, then the transcript rows
/// added since. Otherwise it is built from the transcript alone.
pub(super) fn turn_rows(live: Option<&LiveContext>, transcript: &[ChatMessage]) -> TurnRows {
    if let Some(live) = live
        && let Some(turn) = resume(live, transcript)
    {
        return turn;
    }
    match rows_from_transcript(transcript) {
        Some(mut rows) => {
            collapse_images_before_last(&mut rows, 0);
            TurnRows {
                rows,
                memory: None,
                resumed: false,
                keepable: true,
            }
        }
        None => {
            let mut sent = super::provider_ready_cached_turns(transcript.to_vec());
            super::collapse_inline_image_payloads(&mut sent);
            TurnRows {
                rows: sent.into_iter().map(LiveRow::of).collect(),
                memory: None,
                resumed: false,
                keepable: false,
            }
        }
    }
}

/// Inline image payloads are sent once, with the turn they arrive on, and
/// collapsed in every row before it.
fn collapse_images_before_last(rows: &mut [LiveRow], from: usize) {
    let Some(last) = rows.len().checked_sub(1) else {
        return;
    };
    for row in &mut rows[from.min(last)..last] {
        super::collapse_inline_image_payloads_in(std::slice::from_mut(&mut row.sent));
    }
}

fn resume(live: &LiveContext, transcript: &[ChatMessage]) -> Option<TurnRows> {
    let last_kept = live.rows.last()?;
    let view = transcript_view(&live.rows);
    let accounted = overlap(&view, transcript);
    if accounted == 0 || accounted == transcript.len() {
        // Nothing of the kept rows is in the transcript, or the transcript
        // holds no message for this turn.
        return None;
    }
    let added = &transcript[accounted..];

    // The added rows are folded as they would be behind the last kept row,
    // so a row that merges into it does, and the rest follow it. The fold
    // opens on a user row, so an assistant row gets one in front.
    let lead = usize::from(last_kept.sent.role == "assistant");
    let mut folded: Vec<ChatMessage> = Vec::with_capacity(lead + 1 + added.len());
    if lead == 1 {
        folded.push(ChatMessage::user("x"));
    }
    folded.push(last_kept.sent.clone());
    folded.extend(added.iter().cloned());
    let groups = fold_groups(&folded);
    let ready = super::provider_ready_cached_turns(folded.clone());
    if ready.len() != groups.len() || groups.len() <= lead {
        return None;
    }
    // Group `lead` is the last kept row, with whatever merged into it.
    if groups[lead].first() != Some(&lead) {
        return None;
    }

    let mut rows = live.rows.clone();
    let kept = rows.len();
    let source = |index: usize| added[index - lead - 1].clone();
    let merged_into_last = &groups[lead][1..];
    if !merged_into_last.is_empty() {
        let last = rows.last_mut()?;
        last.sent = ready[lead].clone();
        last.transcript
            .extend(merged_into_last.iter().map(|&index| source(index)));
    }
    for (sent, group) in ready.into_iter().zip(groups).skip(lead + 1) {
        rows.push(LiveRow {
            sent,
            transcript: group.into_iter().map(source).collect(),
        });
    }
    if rows.last()?.sent.role != "user" {
        return None;
    }
    // The last kept row is collapsed too if a turn's message merged into it.
    collapse_images_before_last(&mut rows, kept.saturating_sub(1));

    let memory = (!live.memory.is_empty()).then(|| MemoryPreamble {
        rows: live
            .memory
            .iter()
            .map(|row| MemoryPreambleRow {
                index: row.index + 1,
                ..row.clone()
            })
            .collect(),
        pending_note: None,
    });
    Some(TurnRows {
        rows,
        memory,
        resumed: true,
        keepable: true,
    })
}

/// The todo list the conversation was `last_sent` and a turn built from the
/// transcript alone no longer shows, as the note its message owes. `None`
/// when what was sent is not this transcript's conversation.
pub(super) fn todo_note_lost(
    last_sent: &LiveContext,
    transcript: &[ChatMessage],
    turn: &TurnRows,
) -> Option<String> {
    resume(last_sent, transcript)?;
    let sent = |rows: &[LiveRow]| rows.iter().map(|row| row.sent.clone()).collect::<Vec<_>>();
    zeroclaw_runtime::agent::todo_carry::note_lost_between(
        &sent(&last_sent.rows),
        last_sent.memory.clone(),
        &sent(&turn.rows),
    )
}

/// A turn's request rows matched against the history its tool loop left.
pub(super) struct Settled {
    /// One per row of the history after its system rows, as far as the
    /// turn's own message: the request rows the loop kept, and the trim
    /// breadcrumb if it wrote one.
    rows: Vec<LiveRow>,
    /// The rows the loop added after the turn's own message, as sent.
    added: Vec<ChatMessage>,
    /// Whether the loop removed rows or wrote a breadcrumb.
    pub(super) trimmed: bool,
    /// The memory preambles of the kept rows, by position in `rows`.
    memory: Vec<MemoryPreambleRow>,
    /// Where the turn's own message sits in the history.
    own_history_index: usize,
}

/// Match `request` (the rows a turn was started with, its own message last,
/// as `composed` after the turn context went in front) against `history`,
/// the tool loop's buffer when it returned.
///
/// The loop only ever removes rows, puts a breadcrumb behind the system
/// rows, puts request context around the turn's own message, and appends.
/// So the rows before the turn's message are, newest first, the request's
/// rows with some left out. `None` when the history does not read that way;
/// nothing is kept from the turn then.
pub(super) fn settle(
    request: &TurnRows,
    composed: &str,
    history: &[ChatMessage],
    memory_out: Option<&MemoryPreamble>,
) -> Option<Settled> {
    if !request.keepable {
        return None;
    }
    let system = history.iter().take_while(|m| m.role == "system").count();
    let after = &history[system..];
    let (own, earlier) = request.rows.split_last()?;
    let own_at = after
        .iter()
        .rposition(|m| m.role == "user" && m.content.contains(composed))?;

    let crumb = zeroclaw_runtime::agent::history_trim::breadcrumb();
    let mut rows: Vec<Option<LiveRow>> = vec![None; own_at];
    // Request row index of each kept row, for the memory preambles.
    let mut came_from: Vec<Option<usize>> = vec![None; own_at];
    let mut next = earlier.len();
    for at in (0..own_at).rev() {
        let found = earlier[..next]
            .iter()
            .rposition(|row| same(&row.sent, &after[at]));
        match found {
            Some(index) => {
                rows[at] = Some(earlier[index].clone());
                came_from[at] = Some(index);
                next = index;
            }
            None if at == 0 && same(&after[at], &crumb) => {
                rows[at] = Some(LiveRow::of(after[at].clone()));
            }
            None => return None,
        }
    }
    let trimmed = came_from.iter().flatten().count() != earlier.len()
        || came_from.first().is_some_and(Option::is_none);

    let mut rows: Vec<LiveRow> = rows.into_iter().collect::<Option<_>>()?;
    rows.push(LiveRow {
        sent: after[own_at].clone(),
        transcript: own.transcript.clone(),
    });

    // The preambles of the rows that stayed, at their new positions, and
    // the one this turn put on its own message.
    let carried = request.memory.iter().flat_map(|memory| &memory.rows);
    let mut memory: Vec<MemoryPreambleRow> = carried
        .clone()
        .filter_map(|row| {
            let was = row.index.checked_sub(1)?;
            let now = came_from.iter().position(|from| *from == Some(was))?;
            rows[now]
                .sent
                .content
                .starts_with(row.preamble.as_str())
                .then(|| MemoryPreambleRow {
                    index: now,
                    ..row.clone()
                })
        })
        .collect();
    let known: Vec<&str> = carried.map(|row| row.preamble.as_str()).collect();
    if let Some(this_turn) = memory_out.and_then(|out| {
        out.rows.iter().find(|row| {
            !known.contains(&row.preamble.as_str())
                && after[own_at].content.starts_with(row.preamble.as_str())
        })
    }) {
        memory.push(MemoryPreambleRow {
            index: own_at,
            ..this_turn.clone()
        });
    }

    Some(Settled {
        rows,
        added: after[own_at + 1..].to_vec(),
        trimmed,
        memory,
        own_history_index: system + own_at,
    })
}

impl Settled {
    /// Where the turn's own message sits in the history that was matched.
    pub(super) fn own_history_index(&self) -> usize {
        self.own_history_index
    }

    /// The transcript rows the kept rows stand for, the turn's own message
    /// last: what the transcript is replaced with after a trim.
    pub(super) fn retained_transcript(&self) -> Vec<ChatMessage> {
        transcript_view(&self.rows)
    }

    /// The context to keep once the turn has written `own` to the
    /// transcript behind its message (the tool rows it keeps, then its
    /// reply as delivered), given the `transcript` as it then stands.
    ///
    /// `None` when the transcript does not end with the kept rows and
    /// `own`: something else wrote to it during the turn, and the order the
    /// provider saw is not the transcript's.
    pub(super) fn keep(
        mut self,
        own: &[ChatMessage],
        transcript: &[ChatMessage],
    ) -> Option<LiveContext> {
        let (reply, tool_rows) = self.added.split_last()?;
        if reply.role != "assistant" {
            return None;
        }
        // Each transcript row goes to the sent row it is: a kept tool row
        // reads the same in both. What is left is the reply as delivered.
        let mut left = own;
        for sent in tool_rows {
            let transcript = match left.split_first() {
                Some((first, rest)) if left.len() > 1 && same(first, sent) => {
                    left = rest;
                    vec![first.clone()]
                }
                _ => Vec::new(),
            };
            self.rows.push(LiveRow {
                sent: sent.clone(),
                transcript,
            });
        }
        if left.len() > 1 {
            return None;
        }
        self.rows.push(LiveRow {
            sent: reply.clone(),
            transcript: left.to_vec(),
        });

        // The message this turn was sent with keeps its inline images only
        // for that request.
        let own_at = self.rows.len() - self.added.len() - 1;
        super::collapse_inline_image_payloads_in(std::slice::from_mut(&mut self.rows[own_at].sent));

        let view = transcript_view(&self.rows);
        let lines_up = transcript.len() <= view.len()
            && view[view.len() - transcript.len()..]
                .iter()
                .zip(transcript)
                .all(|(a, b)| same(a, b));
        lines_up.then_some(LiveContext {
            rows: self.rows,
            memory: self.memory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> ChatMessage {
        ChatMessage::user(text)
    }
    fn assistant(text: &str) -> ChatMessage {
        ChatMessage::assistant(text)
    }
    fn sent(rows: &[LiveRow]) -> Vec<ChatMessage> {
        rows.iter().map(|row| row.sent.clone()).collect()
    }
    /// (role, content) of each row, to compare.
    fn read(rows: &[ChatMessage]) -> Vec<(&str, &str)> {
        rows.iter()
            .map(|row| (row.role.as_str(), row.content.as_str()))
            .collect()
    }
    fn history(system: &str, rows: &[ChatMessage]) -> Vec<ChatMessage> {
        std::iter::once(ChatMessage::system(system))
            .chain(rows.iter().cloned())
            .collect()
    }

    /// Run one plain turn over `transcript` (its message already appended)
    /// and return the context it keeps, with the transcript after the turn.
    fn plain_turn(
        live: Option<&LiveContext>,
        transcript: &mut Vec<ChatMessage>,
        context: &str,
        raw_reply: &str,
        delivered: &str,
    ) -> (TurnRows, Option<LiveContext>) {
        let request = turn_rows(live, transcript);
        let mut rows = sent(&request.rows);
        let own = rows.last_mut().expect("own message");
        own.content = format!("{context}{}", own.content);
        let composed = own.content.clone();
        let mut after = history("sys", &rows);
        after.push(assistant(raw_reply));
        let settled = settle(&request, &composed, &after, None);
        let own_rows = [assistant(delivered)];
        transcript.push(own_rows[0].clone());
        let kept = settled.and_then(|settled| settled.keep(&own_rows, transcript));
        (request, kept)
    }

    #[test]
    fn the_next_turn_continues_the_rows_as_they_were_sent() {
        let mut transcript = vec![user("first")];
        let (first, kept) = plain_turn(None, &mut transcript, "[ctx 1] ", "raw one", "one");
        assert!(!first.resumed);
        let kept = kept.expect("a completed turn keeps its rows");

        transcript.push(user("second"));
        let second = turn_rows(Some(&kept), &transcript);
        assert!(second.resumed);
        assert_eq!(
            read(&sent(&second.rows)),
            [
                ("user", "[ctx 1] first"),
                ("assistant", "raw one"),
                ("user", "second")
            ],
            "the turn context and the reply as the model wrote it stay"
        );
        assert_eq!(
            read(&transcript_view(&second.rows)),
            read(&transcript),
            "the rows stand for the transcript as it is"
        );
    }

    #[test]
    fn rows_the_transcript_gained_meanwhile_follow_the_kept_rows() {
        let mut transcript = vec![user("first")];
        let (_, kept) = plain_turn(None, &mut transcript, "[ctx] ", "raw", "delivered");
        let kept = kept.expect("kept");

        // A message nobody answered, then the turn's own.
        transcript.push(user("overheard"));
        transcript.push(user("second"));
        let next = turn_rows(Some(&kept), &transcript);
        assert!(next.resumed);
        assert_eq!(
            read(&sent(&next.rows)),
            [
                ("user", "[ctx] first"),
                ("assistant", "raw"),
                ("user", "overheard\n\nsecond")
            ]
        );
        assert_eq!(read(&transcript_view(&next.rows)), read(&transcript));
    }

    #[test]
    fn kept_rows_survive_the_transcript_cache_dropping_its_front() {
        let mut transcript = vec![user("first")];
        let (_, kept) = plain_turn(None, &mut transcript, "[ctx] ", "raw", "delivered");
        let kept = kept.expect("kept");

        // The cache dropped the conversation's first row.
        let mut cache = transcript[1..].to_vec();
        cache.push(user("second"));
        let next = turn_rows(Some(&kept), &cache);
        assert!(next.resumed);
        assert_eq!(
            next.rows.len(),
            3,
            "the row the cache dropped is still sent"
        );
    }

    #[test]
    fn a_transcript_that_moved_on_without_the_kept_rows_starts_over() {
        let mut transcript = vec![user("first")];
        let (_, kept) = plain_turn(None, &mut transcript, "[ctx] ", "raw", "delivered");
        let kept = kept.expect("kept");

        let replaced = vec![user("a new conversation")];
        let next = turn_rows(Some(&kept), &replaced);
        assert!(!next.resumed);
        assert_eq!(read(&sent(&next.rows)), [("user", "a new conversation")]);
    }

    #[test]
    fn a_write_during_the_turn_keeps_nothing() {
        let mut transcript = vec![user("first")];
        let request = turn_rows(None, &transcript);
        let after = history("sys", &[user("first"), assistant("raw")]);
        let settled = settle(&request, "first", &after, None).expect("settles");
        // Another writer's row landed between the message and the reply.
        transcript.push(user("interleaved"));
        transcript.push(assistant("delivered"));
        assert!(
            settled
                .keep(&[assistant("delivered")], &transcript)
                .is_none()
        );
    }

    #[test]
    fn a_trim_keeps_the_rows_that_stayed_in_their_transcript_form() {
        let mut transcript = vec![user("first")];
        let (_, kept) = plain_turn(None, &mut transcript, "[c1] ", "raw one", "one");
        transcript.push(user("second"));
        let (_, kept) = plain_turn(kept.as_ref(), &mut transcript, "[c2] ", "raw two", "two");
        let kept = kept.expect("kept");

        transcript.push(user("third"));
        let request = turn_rows(Some(&kept), &transcript);
        let crumb = zeroclaw_runtime::agent::history_trim::breadcrumb();
        // The loop dropped the first turn and wrote a breadcrumb.
        let after = history(
            "sys",
            &[
                crumb.clone(),
                user("[c2] second"),
                assistant("raw two"),
                user("[c3] third"),
                assistant("raw three"),
            ],
        );
        let settled = settle(&request, "[c3] third", &after, None).expect("settles");
        assert!(settled.trimmed);
        assert_eq!(
            read(&settled.retained_transcript()),
            [
                (crumb.role.as_str(), crumb.content.as_str()),
                ("user", "second"),
                ("assistant", "two"),
                ("user", "third")
            ],
            "what the trim writes back is the transcript's own rows"
        );
    }

    #[test]
    fn tool_rows_are_kept_as_sent_whether_or_not_the_transcript_holds_them() {
        let transcript = vec![user("probe")];
        let request = turn_rows(None, &transcript);
        let call = assistant("{\"tool_calls\":[1]}");
        let result = ChatMessage::tool("{\"tool_call_id\":\"1\"}");
        let after = history(
            "sys",
            &[
                user("probe"),
                call.clone(),
                result.clone(),
                assistant("raw"),
            ],
        );

        let kept_rows = [call.clone(), result.clone(), assistant("delivered")];
        let mut with_tools = transcript.clone();
        with_tools.extend(kept_rows.iter().cloned());
        let kept = settle(&request, "probe", &after, None)
            .expect("settles")
            .keep(&kept_rows, &with_tools)
            .expect("kept");
        assert_eq!(read(&sent(&kept.rows)), read(&after[1..]));
        assert_eq!(read(&transcript_view(&kept.rows)), read(&with_tools));

        let mut without_tools = transcript.clone();
        without_tools.push(assistant("delivered"));
        let kept = settle(&request, "probe", &after, None)
            .expect("settles")
            .keep(&[assistant("delivered")], &without_tools)
            .expect("kept");
        assert_eq!(read(&sent(&kept.rows)), read(&after[1..]));
        assert_eq!(read(&transcript_view(&kept.rows)), read(&without_tools));
    }

    /// An inline image is sent once, with its turn. The kept row holds the
    /// placeholder, so the turn after it rewrites that one message and every
    /// turn from then on repeats it.
    #[test]
    fn an_inline_image_is_collapsed_once_when_its_turn_ends() {
        let image = "look [IMAGE:data:image/png;base64,AAAA]";
        let mut transcript = vec![user(image)];
        let (first, kept) = plain_turn(None, &mut transcript, "[ctx] ", "raw", "delivered");
        assert!(first.rows[0].sent.content.contains("[IMAGE:data:"));
        let kept = kept.expect("kept");
        let collapsed = kept.rows[0].sent.content.clone();
        assert!(collapsed.starts_with("[ctx] look "), "{collapsed}");
        assert!(!collapsed.contains("[IMAGE:data:"));

        transcript.push(user("second"));
        let second = turn_rows(Some(&kept), &transcript);
        assert!(second.resumed);
        assert_eq!(second.rows[0].sent.content, collapsed);
    }
}
