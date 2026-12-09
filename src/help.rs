//! The help list, generated from the command registry so it cannot
//! drift from completion: every local command, then the server's
//! published commands, the two syntax rows, and the key bindings.

use client_core::LocalCommand;
use harness_api::CommandInfo;

/// Static key-binding rows (`label`, `description`), listing every
/// binding from `src/app/input.rs` including the B9/B11/B13/B14 keys.
const KEY_ROWS: &[(&str, &str)] = &[
    ("Enter", "Send or queue the prompt"),
    ("Alt+Enter / Ctrl+Enter / F6", "Send into the running turn"),
    ("Shift+Enter / Ctrl+J / \\+Enter", "Insert a newline"),
    ("Up / Down within the draft", "Move between lines first"),
    ("Up / Down or Ctrl+P / Ctrl+N", "Browse prompt history"),
    (
        "Down past the newest prompt",
        "List running shells and subagents",
    ),
    ("Ctrl+Up / Ctrl+Down", "Select a group, tool call or shell"),
    (
        "Enter on an empty prompt",
        "Expand or collapse the selection",
    ),
    ("Ctrl+O or F3", "Toggle transcript detail"),
    ("F8", "Toggle details for the row at the reading position"),
    ("[ / ] on an empty prompt", "Page through nested tool calls"),
    ("Page Up / Page Down", "Scroll the transcript"),
    ("Ctrl+Page Up", "Ask the server for an older history page"),
    ("Ctrl+End", "Follow the live transcript"),
    ("Ctrl+F", "Find in the loaded transcript"),
    ("Ctrl+G / Ctrl+Shift+G", "Find the next or previous match"),
    ("Shift+Tab / Alt+Shift+Tab", "Next or previous agent"),
    ("Alt+P or F10", "Choose the model"),
    ("F11", "Choose the agent"),
    (
        "Alt+E / Alt+Shift+E",
        "Next or previous model variant (effort)",
    ),
    ("F2", "Switch between the session overview and conversation"),
    ("Left on an empty prompt", "Open the overview"),
    ("F7", "Create an empty session from the overview"),
    ("F4 or /requests", "Review a pending permission or question"),
    ("F5", "Interrupt the current session"),
    ("F9", "Open or close changes for the latest turn"),
    ("F12", "Review jobs and shell output"),
    (
        "Shift+F12 or Ctrl+B",
        "Background tools in the current session",
    ),
    ("Ctrl+A / Ctrl+E", "Start / end of the current line"),
    ("Ctrl+K / Ctrl+U", "Kill to line end / start"),
    (
        "Ctrl+W / Alt+Backspace / Ctrl+Backspace",
        "Delete the word before the caret",
    ),
    ("Alt+D / Ctrl+Delete", "Delete the word after the caret"),
    ("Alt+B / Alt+F / Ctrl+Left / Ctrl+Right", "Move by word"),
    ("Esc", "Close a panel, interrupt, or return to the parent"),
    ("Esc Esc", "Clear the draft"),
    ("? or F1", "Show command help"),
    (
        "Ctrl+C",
        "Interrupt, else clear the prompt, else twice to exit",
    ),
];

/// `(label, description)` rows for the help screen: every
/// `LocalCommand::ALL` as `/name`, then the server commands (same
/// filter as `completion::items`), the syntax rows, then the keys.
#[must_use]
pub fn rows(server: &[CommandInfo]) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = LocalCommand::ALL
        .into_iter()
        .map(|command| {
            (
                format!("/{}", command.name()),
                command.description().to_owned(),
            )
        })
        .collect();
    for command in server {
        if LocalCommand::from_name(&command.name).is_some() {
            continue;
        }
        let detail = command
            .description
            .clone()
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "server command".to_owned());
        rows.push((format!("/{}", command.name), plain(&detail)));
    }
    rows.push((
        "!<command>".to_owned(),
        "Run a shell command through OpenCode".to_owned(),
    ));
    rows.push(("//<text>".to_owned(), "Send a literal slash".to_owned()));
    rows.push(("Keys".to_owned(), String::new()));
    for (label, description) in KEY_ROWS {
        rows.push(((*label).to_owned(), (*description).to_owned()));
    }
    rows
}

/// Server text on one row without terminal controls (same rule as
/// `completion::plain`).
fn plain(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::rows;
    use client_core::LocalCommand;
    use harness_api::CommandInfo;

    #[test]
    fn every_local_command_appears_in_the_help_rows() {
        let server = vec![CommandInfo {
            name: "goal".to_owned(),
            description: Some("keep working until an objective is met".to_owned()),
        }];
        let rows = rows(&server);
        for command in LocalCommand::ALL {
            let label = format!("/{}", command.name());
            assert!(
                rows.iter().any(|(row_label, _)| row_label == &label),
                "help rows missing {label}"
            );
        }
        assert!(rows.iter().any(|(label, _)| label == "/goal"));
        assert!(rows.iter().any(|(label, _)| label == "!<command>"));
        assert!(rows.iter().any(|(label, _)| label == "//<text>"));
        assert!(
            rows.iter().any(|(label, _)| label.starts_with("Ctrl+W")),
            "readline keys are listed"
        );
        assert!(
            rows.iter().any(|(label, _)| label == "? or F1"),
            "the B14 help alternative is listed"
        );
    }
}
