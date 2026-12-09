//! Slash-command completion from the reference composer (`completeCommand`):
//! while the prompt is a bare `/prefix`, local commands then the server's
//! published commands that start with it are listed under the prompt.

use client_core::LocalCommand;
use harness_api::CommandInfo;

/// How many candidates the list paints (`items.slice(0, 8)`).
pub const VISIBLE: usize = 8;

/// One candidate: what is shown and what accepting it writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    pub insert: String,
    /// Byte offset of the caret after accepting (for a mention, right
    /// after the inserted token; for a slash command, after the insert).
    pub cursor: usize,
    /// Whether the row can be selected/accepted (status rows cannot).
    pub selectable: bool,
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
    let local = LocalCommand::ALL
        .into_iter()
        .filter(|command| command.name().starts_with(prefix))
        .map(|command| (command.name().to_owned(), command.description().to_owned()));
    let server = server
        .iter()
        .filter(|command| {
            command.name.starts_with(prefix) && LocalCommand::from_name(&command.name).is_none()
        })
        .map(|command| {
            let detail = command
                .description
                .clone()
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "server command".to_owned());
            (command.name.clone(), detail)
        });
    let items: Vec<Item> = local
        .chain(server)
        .map(|(name, detail)| {
            let insert = format!("/{name} ");
            Item {
                label: format!("/{name}"),
                detail: plain(&detail),
                cursor: insert.len(),
                insert,
                selectable: true,
            }
        })
        .collect();
    if items.len() == 1 && items[0].label == text {
        return Vec::new();
    }
    items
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
    let row = |name: &str, detail: &str| {
        let token = client_core::mention_token(name);
        Item {
            label: plain(&token),
            detail: detail.to_owned(),
            cursor: before.len() + token.len() + spacer.len(),
            insert: format!("{before}{token}{spacer}{after}"),
            selectable: true,
        }
    };
    let mut items: Vec<Item> = client_core::mentionable_agents(agents, &mention.path)
        .into_iter()
        .map(|agent| row(&agent.id, "Agent"))
        .collect();
    items.extend(files.iter().map(|entry| {
        let kind = if entry.kind == "directory" {
            "Folder"
        } else {
            "File"
        };
        row(&entry.path, kind)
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
        assert_eq!(
            labels,
            [
                "/goal keep working until an objective is met",
                "/go-fast server command"
            ]
        );
        assert_eq!(items("/c", &server)[0].label, "/compact");
        assert!(items("/compact", &server).is_empty(), "already typed");
        assert!(items("/goal x", &server).is_empty(), "arguments close it");
        assert!(items("hello", &server).is_empty());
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
        assert_eq!(items[0].label, "@explore");
        assert_eq!(items[0].detail, "Agent");
        assert_eq!(items[0].insert, "look at @explore please");
        assert_eq!(
            items[0].cursor, 16,
            "before + token, no spacer because text follows"
        );
        assert!(items[0].selectable);
        assert!(mention_items("plain text", 5, &agents, &files).is_empty());
    }
}
