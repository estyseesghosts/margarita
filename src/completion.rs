//! Slash-command completion from the reference composer (`completeCommand`):
//! while the prompt is a bare `/prefix`, local commands then the server's
//! published commands that start with it are listed under the prompt.

use client_core::LocalCommand;
use harness_api::CommandInfo;

/// How many candidates the list paints (C3-05: exactly 5 rows).
pub const VISIBLE: usize = 5;

/// One candidate: what is shown and what accepting it writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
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
pub fn items(text: &str, server: &[CommandInfo]) -> Vec<Item> {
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
    let lower = haystack.to_lowercase();
    lower
        .find(query_lower)
        .map(|start| (start + skip)..(start + skip + query_lower.len()))
}

/// `@` completion as Sandcat desktop offers it: while an `@reference` is
/// being typed at `cursor`, the mentionable agents at once, then the
/// server's matching files and folders once they arrive. Accepting writes
/// the whole draft with the token in place of what was typed.
#[must_use]
pub fn mention_items(
    text: &str,
    cursor: usize,
    agents: &[harness_api::AgentInfo],
    files: &[harness_api::FsEntry],
) -> Vec<Item> {
    let Some(mention) = client_core::file_reference::active_mention(text, cursor) else {
        return Vec::new();
    };
    let before = &text[..mention.start];
    let after = &text[cursor..];
    let spacer = if after.starts_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let row = |name: &str, glyph: char, is_folder: bool, is_path: bool| {
        let token = client_core::mention_token(name);
        let display_name = if is_folder && !name.ends_with('/') {
            format!("{name}/")
        } else {
            name.to_owned()
        };
        Item {
            label_match: None,
            detail_match: None,
            label: plain(&format!("{glyph} {display_name}")),
            detail: String::new(),
            cursor: before.len() + token.len() + spacer.len(),
            insert: format!("{before}{token}{spacer}{after}"),
            selectable: true,
            is_path,
        }
    };
    let mut items: Vec<Item> = client_core::mentionable_agents(agents, &mention.path)
        .into_iter()
        .map(|agent| row(&agent.id, '*', false, false))
        .collect();
    items.extend(files.iter().map(|entry| {
        let is_folder = entry.kind == "directory";
        row(&entry.path, '+', is_folder, true)
    }));
    if items.len() == 1 && items[0].insert.trim_end() == text.trim_end() {
        return Vec::new();
    }
    items
}

/// Server text on one row without terminal controls.
fn plain(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use unicode_width::UnicodeWidthStr as _;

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
        assert_eq!(items("/c", &server)[0].label, "/compact");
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
        assert_eq!(labels, ["/sketch", "/task", "/other"], "{labels:?}");
        // label_match recorded
        let first = items("/sk", &server)[0].clone();
        assert_eq!(first.label_match, Some(1..3));
        // case-insensitive
        assert!(!items("/SK", &server).is_empty());
        assert_eq!(VISIBLE, 5);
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
        // C3-06 glyph form: "* <name>", empty detail; insert unchanged.
        assert_eq!(items[0].label, "* explore");
        assert_eq!(items[0].detail, "");
        assert_eq!(items[0].insert, "look at @explore please");
        assert_eq!(
            items[0].cursor, 16,
            "before + token, no spacer because text follows"
        );
        assert!(items[0].selectable);
        assert!(mention_items("plain text", 5, &agents, &files).is_empty());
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
        // truncate_middle keeps filename at 80-col column budget
        let budget = 60usize;
        let truncated = crate::ui::truncate_middle(&items[0].label, budget);
        assert!(
            truncated.ends_with(".rs") && truncated.contains("ffff"),
            "{truncated}"
        );
        assert!(truncated.width() <= budget, "{}", truncated.width());
    }
}
