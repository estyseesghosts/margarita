//! Slash-command completion from the reference composer (`completeCommand`):
//! while the prompt is a bare `/prefix`, local commands then the server's
//! published commands that start with it are listed under the prompt.

use client_core::LocalCommand;
use harness_api::CommandInfo;

/// How many candidates the list paints (C3-05: exactly 5 rows).
pub(crate) const VISIBLE: usize = 5;

/// One candidate: what is shown and what accepting it writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Item {
    pub label: String,
    pub detail: String,
    /// Byte range in `label` matched by the query (bold, C3-05).
    pub label_match: Option<std::ops::Range<usize>>,
    /// Byte range in `detail` matched by the query (bold, C3-05).
    pub detail_match: Option<std::ops::Range<usize>>,
    pub insert: String,
    /// Byte offset of the caret after accepting (for a mention, right
    /// after the inserted token; for a slash command, after the insert).
    pub cursor: usize,
    /// Whether the row can be selected/accepted (status rows cannot).
    pub selectable: bool,
    /// Whether `label` is a file/folder path (truncate_middle, C3-06).
    pub is_path: bool,
}

/// Candidates for `text`, or none when the list should be closed: not a
/// bare `/prefix`, nothing matches, or the only match is already typed.
#[must_use]
pub(crate) fn items(text: &str, server: &[CommandInfo]) -> Vec<Item> {
    let Some(prefix) = text.strip_prefix('/') else {
        return Vec::new();
    };
    if text.contains(char::is_whitespace) {
        return Vec::new();
    }
    let query = prefix.to_lowercase();
    // (rank, is_server, name, detail)
    let mut ranked: Vec<(u8, u8, String, String)> = Vec::new();
    for command in LocalCommand::ALL {
        let name = command.name().to_owned();
        if let Some(rank) = match_rank(&name, command.description(), &query) {
            ranked.push((rank, 0, name, command.description().to_owned()));
        }
    }
    for (name, description) in crate::local_extension::CATALOG {
        if let Some(rank) = match_rank(name, description, &query) {
            ranked.push((rank, 0, (*name).to_owned(), (*description).to_owned()));
        }
    }
    for command in server {
        if LocalCommand::from_name(&command.name).is_some() {
            continue;
        }
        let detail = command
            .description
            .clone()
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "server command".to_owned());
        if let Some(rank) = match_rank(&command.name, &detail, &query) {
            ranked.push((rank, 1, command.name.clone(), detail));
        }
    }
    ranked.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    let items: Vec<Item> = ranked
        .into_iter()
        .map(|(_rank, _srv, name, detail)| {
            let insert = format!("/{name} ");
            let label = format!("/{name}");
            Item {
                label_match: find_range_ci(&label, &query, 0),
                detail_match: find_range_ci(&detail, &query, 0),
                label,
                detail: plain(&detail),
                cursor: insert.len(),
                insert,
                selectable: true,
                is_path: false,
            }
        })
        .collect();
    if items.len() == 1 && items[0].label == text {
        return Vec::new();
    }
    items
}

/// Rank: 0 name starts, 1 name contains, 2 description contains.
fn match_rank(name: &str, description: &str, query_lower: &str) -> Option<u8> {
    if query_lower.is_empty() {
        return Some(0);
    }
    let name_lower = name.to_lowercase();
    if name_lower.starts_with(query_lower) {
        Some(0)
    } else if name_lower.contains(query_lower) {
        Some(1)
    } else if description.to_lowercase().contains(query_lower) {
        Some(2)
    } else {
        None
    }
}

fn find_range_ci(haystack: &str, query_lower: &str, skip: usize) -> Option<std::ops::Range<usize>> {
    if query_lower.is_empty() {
        return None;
    }
    // Lowercasing can change byte lengths (İ folds to i plus a combining
    // dot), so a byte range found in the folded string is not a range in
    // the original. Build the folded string with a per-character map back
    // to original byte offsets and translate the match through it.
    let mut lower = String::with_capacity(haystack.len());
    // (folded_start, original_start, original_end) per original char.
    let mut segments: Vec<(usize, usize, usize)> = Vec::new();
    for (original_start, character) in haystack.char_indices() {
        let folded_start = lower.len();
        for folded in character.to_lowercase() {
            lower.push(folded);
        }
        segments.push((
            folded_start,
            original_start,
            original_start + character.len_utf8(),
        ));
    }
    let match_start = lower.find(query_lower)?;
    let match_end = match_start + query_lower.len();
    let start = map_folded(&segments, lower.len(), match_start, false);
    let end = map_folded(&segments, lower.len(), match_end, true);
    Some((start + skip)..(end + skip))
}

/// Translates a byte offset in the folded string back to the original:
/// the start of the character holding the offset, or its end at a match end.
fn map_folded(
    segments: &[(usize, usize, usize)],
    lower_len: usize,
    folded: usize,
    is_end: bool,
) -> usize {
    if segments.is_empty() {
        return 0;
    }
    if folded >= lower_len {
        return segments.last().expect("non-empty").2;
    }
    let needle = if is_end {
        folded.saturating_sub(1)
    } else {
        folded
    };
    for (index, segment) in segments.iter().enumerate() {
        let segment_end = segments.get(index + 1).map_or(lower_len, |next| next.0);
        if segment.0 <= needle && needle < segment_end {
            return if is_end { segment.2 } else { segment.1 };
        }
    }
    segments.last().expect("non-empty").2
}

/// `@` completion as Sandcat desktop offers it: while an `@reference` is
/// being typed at `cursor`, the mentionable agents at once, then the
/// server's matching files and folders once they arrive. Accepting writes
/// the whole draft with the token in place of what was typed.
#[must_use]
pub(crate) fn mention_items(
    text: &str,
    cursor: usize,
    agents: &[harness_api::AgentInfo],
    files: &[harness_api::FsEntry],
) -> Vec<Item> {
    let mut cursor = cursor.min(text.len());
    while cursor > 0 && !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let Some(mention) = client_core::file_reference::active_mention(text, cursor) else {
        return Vec::new();
    };
    let mut start = mention.start.min(cursor);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let before = &text[..start];
    let after = &text[cursor..];
    let spacer = if after.starts_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let row = |name: &str, glyph: char, is_folder: bool, is_path: bool| {
        // A directory token keeps its trailing slash so accepting it opens
        // the directory instead of searching for its name.
        let token_name = if is_folder && !name.ends_with('/') {
            format!("{name}/")
        } else {
            name.to_owned()
        };
        let token = client_core::mention_token(&token_name)?;
        let display_name = if is_folder && !name.ends_with('/') {
            format!("{name}/")
        } else {
            name.to_owned()
        };
        Some(Item {
            label_match: None,
            detail_match: None,
            label: plain(&format!("{glyph} {display_name}")),
            detail: String::new(),
            cursor: before.len() + token.len() + spacer.len(),
            insert: format!("{before}{token}{spacer}{after}"),
            selectable: true,
            is_path,
        })
    };
    let mut items: Vec<Item> = client_core::mentionable_agents(agents, &mention.path)
        .into_iter()
        .filter_map(|agent| row(&agent.id, '*', false, false))
        .collect();
    items.extend(files.iter().filter_map(|entry| {
        let is_folder = entry.kind == "directory";
        row(&entry.path, '+', is_folder, true)
    }));
    // The breadcrumb goes up one directory and sits last, so the first row
    // stays the best match: Enter on a directory row descends.
    let trimmed = mention.path.trim_end_matches('/');
    let parent = trimmed.rsplit_once('/').map_or("", |(parent, _)| parent);
    let parent_token = if parent.is_empty() {
        client_core::mention_token("")
    } else {
        client_core::mention_token(&format!("{parent}/"))
    };
    if let Some(token) = parent_token.filter(|_| !trimmed.is_empty()) {
        let label = if parent.is_empty() {
            "↑ up to the root".to_owned()
        } else {
            format!("↑ up to {parent}/")
        };
        items.push(Item {
            label_match: None,
            detail_match: None,
            label: plain(&label),
            detail: String::new(),
            cursor: before.len() + token.len() + spacer.len(),
            insert: format!("{before}{token}{spacer}{after}"),
            selectable: true,
            is_path: false,
        });
    }
    if items.len() == 1 && items[0].insert.trim_end() == text.trim_end() {
        return Vec::new();
    }
    items
}

/// The directory part of a mention path, in the spelling the server lists:
/// a path ending in `/` is already a directory, otherwise the last segment is
/// the leaf being typed.
pub(crate) fn mention_directory(path: &str) -> &str {
    if path.ends_with('/') {
        return path;
    }
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

/// Server entries narrowed to the leaf being typed. An empty leaf keeps the
/// whole listing, which is what a descended directory shows.
pub(crate) fn filter_mention_entries(
    path: &str,
    entries: Vec<harness_api::FsEntry>,
) -> Vec<harness_api::FsEntry> {
    let leaf = path.rsplit('/').next().unwrap_or(path);
    if leaf.is_empty() {
        return entries;
    }
    let leaf = leaf.to_lowercase();
    entries
        .into_iter()
        .filter(|entry| {
            let name = entry
                .path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&entry.path)
                .to_lowercase();
            name.starts_with(&leaf)
        })
        .collect()
}

/// Server text on one row without terminal controls.
fn plain(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, description: Option<&str>) -> CommandInfo {
        CommandInfo {
            name: name.to_owned(),
            description: description.map(str::to_owned),
        }
    }

    #[test]
    fn lists_local_then_server_commands_for_a_bare_prefix() {
        let server = [
            command("goal", Some("keep working until an objective is met")),
            command("compact", Some("shadowed by the local command")),
            command("go-fast", None),
        ];
        let labels: Vec<String> = items("/go", &server)
            .into_iter()
            .map(|item| format!("{} {}", item.label, item.detail))
            .collect();
        // C3-05 within-rank order is by name ("go-fast" < "goal").
        assert_eq!(
            labels,
            [
                "/go-fast server command",
                "/goal keep working until an objective is met"
            ]
        );
        assert_eq!(items("/c", &server)[0].label, "/children");
        assert_eq!(items("/com", &server)[0].label, "/compact");
        assert!(items("/compact", &server).is_empty(), "already typed");
        assert!(items("/goal x", &server).is_empty(), "arguments close it");
        assert!(items("hello", &server).is_empty());
    }

    #[test]
    fn slash_ranking_puts_starts_first_then_contains_then_description() {
        // /sk query: "sketch" (starts) via server, "task" contains, desc-only last.
        let server = [
            command("task", Some("run it")),
            command("other", Some("ask about skills")),
            command("sketch", Some("draw")),
        ];
        let labels: Vec<String> = items("/sk", &server).into_iter().map(|i| i.label).collect();
        assert_eq!(
            labels,
            ["/skills", "/sketch", "/task", "/other"],
            "{labels:?}"
        );
        // label_match recorded
        let first = items("/sk", &server)[0].clone();
        assert_eq!(first.label_match, Some(1..3));
        // case-insensitive
        assert!(!items("/SK", &server).is_empty());
        assert_eq!(VISIBLE, 5);
    }

    #[test]
    fn case_insensitive_ranges_map_back_to_original_bytes() {
        // İ folds to two chars, shifting folded byte offsets; the range
        // must still slice the original label correctly.
        let server = [command("İgoal", Some("keep going"))];
        let found = items("/goal", &server);
        assert_eq!(found.len(), 1, "{found:?}");
        let range = found[0].label_match.clone().expect("match range");
        assert_eq!(
            &found[0].label[range.clone()],
            "goal",
            "{range:?} into {:?}",
            found[0].label
        );
        assert_eq!(find_range_ci("İgoal", "goal", 0), Some(2..6));
        assert_eq!(
            &"İgoal"[find_range_ci("İgoal", "goal", 0).expect("range")],
            "goal"
        );
    }

    #[test]
    fn a_typed_reference_offers_agents_then_server_files() {
        let wire: Vec<protocol_v2::AgentInfo> = serde_json::from_value(serde_json::json!([
            {"id": "explore", "name": "Explore", "mode": "subagent"},
            {"id": "build", "name": "Build", "mode": "primary"},
        ]))
        .expect("agents");
        let agents: Vec<_> = wire.iter().map(backend_opencode::agent_info).collect();
        let files: Vec<harness_api::FsEntry> =
            serde_json::from_value(serde_json::json!([{"path": "src/explain.rs", "type": "file"}]))
                .unwrap_or_default();
        let text = "look at @ex please";
        let items = mention_items(text, "look at @ex".len(), &agents, &files);
        let agent = items
            .iter()
            .find(|item| item.label.starts_with("* "))
            .expect("the agent row");
        // C3-06 glyph form: "* <name>", empty detail; insert unchanged.
        assert_eq!(agent.label, "* explore");
        assert_eq!(agent.detail, "");
        assert_eq!(agent.insert, "look at @explore please");
        assert_eq!(
            agent.cursor, 16,
            "before + token, no spacer because text follows"
        );
        assert!(agent.selectable);
        assert!(mention_items("plain text", 5, &agents, &files).is_empty());
    }

    #[test]
    fn mention_items_tolerates_out_of_range_and_mid_codepoint_cursors() {
        drop(mention_items("see @a", usize::MAX, &[], &[]));
        drop(mention_items("é@a", 1, &[], &[]));
        drop(mention_items("é@a", 999, &[], &[]));
    }

    #[test]
    fn mention_glyphs_folders_and_long_paths() {
        let long_path = format!("{}/{}.rs", "dir/".repeat(20), "f".repeat(20));
        let files: Vec<harness_api::FsEntry> = vec![
            harness_api::FsEntry {
                path: long_path.clone(),
                kind: "file".to_owned(),
            },
            harness_api::FsEntry {
                path: "src/nested".to_owned(),
                kind: "directory".to_owned(),
            },
        ];
        let items = mention_items("see @", 5, &[], &files);
        assert_eq!(items.len(), 2);
        assert!(items[0].label.starts_with("+ "), "{:?}", items[0].label);
        assert!(items[0].is_path);
        assert!(items[1].label.ends_with('/'), "{:?}", items[1].label);
        // The long path label keeps its filename end intact; width
        // fitting happens at paint time, not in the label.
        assert!(items[0].label.ends_with(".rs"), "{}", items[0].label);
        assert!(items[0].label.contains("ffff"), "{}", items[0].label);
    }

    #[test]
    fn a_breadcrumb_row_goes_up_one_directory_and_is_absent_at_the_root() {
        let text = "look at @src/ap";
        let cursor = text.len();
        let items = mention_items(text, cursor, &[], &[]);
        let up = items.last().expect("the breadcrumb");
        assert_eq!(up.label, "↑ up to src/");
        assert_eq!(up.insert, "look at @src/ ");
        assert_eq!(up.cursor, "look at @src/ ".len());
        assert!(up.selectable);

        // Inside a directory the row still goes up exactly one level.
        let text = "look at @src/";
        let items = mention_items(text, text.len(), &[], &[]);
        let up = items.last().expect("the breadcrumb");
        assert_eq!(up.label, "↑ up to the root");
        assert_eq!(up.insert, "look at @ ");

        // At the root there is nowhere to go.
        let root = mention_items("look at @", 9, &[], &[]);
        assert!(root.is_empty(), "{root:?}");
    }

    #[test]
    fn a_directory_row_insists_on_its_trailing_slash_so_enter_descends() {
        let files: Vec<harness_api::FsEntry> = vec![harness_api::FsEntry {
            path: "src/nested".to_owned(),
            kind: "directory".to_owned(),
        }];
        let text = "see @nes";
        let items = mention_items(text, text.len(), &[], &files);
        let directory = items
            .iter()
            .find(|item| item.label.contains("nested"))
            .expect("the directory row");
        assert!(directory.label.ends_with('/'), "{}", directory.label);
        assert_eq!(directory.insert, "see @src/nested/ ");
    }

    #[test]
    fn a_mention_path_splits_into_a_listed_directory_and_a_leaf() {
        assert_eq!(mention_directory(""), "");
        assert_eq!(mention_directory("src"), "");
        assert_eq!(mention_directory("src/ap"), "src");
        assert_eq!(mention_directory("src/"), "src/");
        assert_eq!(mention_directory("src/nested/"), "src/nested/");
    }

    #[test]
    fn a_listing_is_narrowed_to_the_leaf_being_typed() {
        let entries = vec![
            harness_api::FsEntry {
                path: "src/main.rs".to_owned(),
                kind: "file".to_owned(),
            },
            harness_api::FsEntry {
                path: "src/module".to_owned(),
                kind: "directory".to_owned(),
            },
            harness_api::FsEntry {
                path: "docs/readme.md".to_owned(),
                kind: "file".to_owned(),
            },
        ];
        let paths = |entries: Vec<harness_api::FsEntry>| -> Vec<String> {
            entries.into_iter().map(|entry| entry.path).collect()
        };
        assert_eq!(
            paths(filter_mention_entries("src/m", entries.clone())),
            ["src/main.rs", "src/module"]
        );
        assert_eq!(
            filter_mention_entries("src/", entries.clone()).len(),
            3,
            "a descended directory keeps the whole listing"
        );
        assert!(filter_mention_entries("src/zz", entries).is_empty());
    }
}
