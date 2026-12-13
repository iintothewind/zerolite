//! Tell the model which tool it meant when it calls one that does not exist.
//!
//! ZeroLite: a call under a wrong name used to come back as a bare
//! `Unknown tool: X` (native calls) or a generic parse error (calls written as
//! text), so a model repeated the same wrong name until its retries ran out
//! (conversation 6e3225e1: `web_search` for `web_search_tool`). The hint names
//! the closest callable tools so the next attempt can correct itself.

/// Above this many callable tools a "no close match" hint stops listing them.
const MAX_LISTED_TOOLS: usize = 40;
/// At most this many "did you mean" candidates.
const MAX_SUGGESTIONS: usize = 3;

/// The callable names closest to `name`, best first: its alias, then names
/// that contain it or that it contains, then names a few edits away.
pub(crate) fn suggest_tool_names<'a>(name: &str, available: &'a [String]) -> Vec<&'a str> {
    let full = name.trim().to_ascii_lowercase();
    let wanted = full.rsplit_once('.').map_or(full.as_str(), |(_, s)| s);
    if wanted.is_empty() {
        return Vec::new();
    }
    let alias = zeroclaw_tool_call_parser::map_tool_name_alias(wanted);
    let max_edits = (wanted.chars().count() / 4).clamp(1, 3);

    let mut scored: Vec<(usize, usize, &str)> = available
        .iter()
        .filter_map(|candidate| {
            let lower = candidate.to_ascii_lowercase();
            if lower == full {
                return None;
            }
            let rank = if lower == alias || lower == wanted {
                0
            } else if wanted.len() >= 4 && (lower.contains(wanted) || wanted.contains(&lower)) {
                1
            } else if levenshtein(wanted, &lower) <= max_edits {
                2
            } else {
                return None;
            };
            Some((rank, levenshtein(wanted, &lower), candidate.as_str()))
        })
        .collect();
    scored.sort();
    scored.dedup_by(|a, b| a.2 == b.2);
    scored
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(_, _, name)| name)
        .collect()
}

/// One-paragraph feedback for a call to `name`, which is not callable.
pub(crate) fn unknown_tool_hint(name: &str, available: &[String]) -> String {
    let head = format!("`{name}` is not an available tool.");
    let suggestions = suggest_tool_names(name, available);
    match suggestions.as_slice() {
        [one] => format!("{head} Did you mean `{one}`? Call it again with that name."),
        [] if available.is_empty() => head,
        [] if available.len() > MAX_LISTED_TOOLS => {
            format!("{head} Call one of the tools declared in this request.")
        }
        [] => {
            let mut names: Vec<&str> = available.iter().map(String::as_str).collect();
            names.sort_unstable();
            format!("{head} Available tools: {}.", names.join(", "))
        }
        many => {
            let list = many
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{head} Did you mean one of {list}? Call it again with the right name.")
        }
    }
}

/// The hint only when there is a close name to offer. Native calls use this:
/// their request already declares every tool, so listing them adds nothing,
/// and an unrelated name keeps the bare `Unknown tool` answer.
pub(crate) fn unknown_tool_suggestion(name: &str, available: &[String]) -> Option<String> {
    (!suggest_tool_names(name, available).is_empty()).then(|| unknown_tool_hint(name, available))
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn alias_comes_first() {
        let available = tools(&["web_fetch", "web_search_tool", "shell"]);
        assert_eq!(
            suggest_tool_names("web_search", &available),
            vec!["web_search_tool"]
        );
        assert_eq!(
            unknown_tool_hint("web_search", &available),
            "`web_search` is not an available tool. Did you mean `web_search_tool`? Call it again with that name."
        );
    }

    #[test]
    fn containment_and_typos_are_suggested() {
        let available = tools(&["memory_recall", "memory_store", "file_read", "shell"]);
        assert_eq!(
            suggest_tool_names("memory_recal", &available)[0],
            "memory_recall"
        );
        assert_eq!(
            suggest_tool_names("file_raed", &available),
            vec!["file_read"]
        );
        assert_eq!(
            suggest_tool_names("mcp.file_read", &available),
            vec!["file_read"]
        );
    }

    #[test]
    fn several_candidates_are_listed() {
        let available = tools(&["memory_recall", "memory_store", "memory_forget"]);
        let hint = unknown_tool_hint("memory", &available);
        assert!(hint.starts_with("`memory` is not an available tool. Did you mean one of "));
        assert!(hint.contains("`memory_recall`") && hint.contains("`memory_store`"));
    }

    #[test]
    fn no_match_lists_the_callable_tools_or_points_at_the_declared_list() {
        let available = tools(&["shell", "file_read"]);
        assert_eq!(
            unknown_tool_hint("teleport", &available),
            "`teleport` is not an available tool. Available tools: file_read, shell."
        );
        let many: Vec<String> = (0..=MAX_LISTED_TOOLS)
            .map(|i| format!("tool_{i:03}"))
            .collect();
        assert_eq!(
            unknown_tool_hint("teleport", &many),
            "`teleport` is not an available tool. Call one of the tools declared in this request."
        );
        assert_eq!(
            unknown_tool_hint("teleport", &[]),
            "`teleport` is not an available tool."
        );
    }

    #[test]
    fn suggestion_only_when_a_close_name_exists() {
        let available = tools(&["echo", "calculator"]);
        assert_eq!(
            unknown_tool_suggestion("echoo", &available).as_deref(),
            Some(
                "`echoo` is not an available tool. Did you mean `echo`? Call it again with that name."
            )
        );
        assert_eq!(unknown_tool_suggestion("cron_list", &available), None);
    }

    #[test]
    fn an_exact_name_is_never_suggested_back() {
        let available = tools(&["shell"]);
        assert!(suggest_tool_names("SHELL", &available).is_empty());
    }
}
