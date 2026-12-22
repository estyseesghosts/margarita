//! The help list, generated from the command registry so it cannot
//! drift from completion: every local command, then the server's
//! published commands, the two syntax rows, and the key bindings.

use client_core::LocalCommand;
use harness_api::CommandInfo;

/// Static key-binding rows (`label`, `description`), listing every
/// binding from `src/app/shell/input.rs` and the per-domain leaves under
/// `src/app/shell/update/`, including the B9/B11/B13/B14 keys.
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
    (
        "Ctrl+Page Up",
        "Ask the server for an older history page; retry a failed history load",
    ),
    ("Ctrl+End", "Follow the live transcript"),
    ("Ctrl+F", "Find in the loaded transcript"),
    ("Ctrl+G / Ctrl+Shift+G", "Find the next or previous match"),
    ("Shift+Tab / Alt+Shift+Tab", "Next or previous agent"),
    (
        "Alt+M / Ctrl+Shift+Tab",
        "Cycle permission mode (Ctrl+Shift+Tab where the terminal reports it distinctly)",
    ),
    (
        "Alt+Shift+M",
        "Cycle the sandbox policy where the harness offers one",
    ),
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
    ("F9", "Open or close changes for the latest turn"),
    ("F12", "Review jobs and shell output"),
    ("X in the job list", "Kill the shell or stop the subagent"),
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
    ("Esc Esc", "Clear the draft, or open rewind when idle"),
    ("? or F1", "Show command help"),
    (
        "Ctrl+C",
        "Interrupt, else clear the prompt, else twice to exit",
    ),
];

/// Commands and key prefixes the visible harness does not offer.
///
/// A hidden command stays in the list with a one-line reason instead of
/// its usual description, and a hidden key row is replaced by that same
/// one line. Nothing is advertised as working when it would only refuse.
pub(crate) struct Unavailable<'a> {
    /// Local command names (without the slash) the harness lacks.
    pub commands: &'a [&'a str],
    /// Key-row label prefixes the harness lacks.
    pub keys: &'a [&'a str],
}

const UNAVAILABLE: &str = "Unavailable on this harness";

/// `(label, description)` rows for the help screen: every
/// `LocalCommand::ALL` as `/name`, then the server commands (same
/// filter as `completion::items`), the syntax rows, then the keys.
#[must_use]
pub(crate) fn rows(server: &[CommandInfo], unavailable: &Unavailable<'_>) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = LocalCommand::ALL
        .into_iter()
        .map(|command| {
            let description = if unavailable.commands.contains(&command.name()) {
                UNAVAILABLE.to_owned()
            } else {
                command.description().to_owned()
            };
            (format!("/{}", command.name()), description)
        })
        .collect();
    for (name, description) in crate::local_extension::CATALOG {
        let description = if unavailable.commands.contains(name) {
            UNAVAILABLE.to_owned()
        } else {
            (*description).to_owned()
        };
        rows.push((format!("/{name}"), description));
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
        rows.push((format!("/{}", command.name), plain(&detail)));
    }
    if !unavailable.keys.contains(&"!<command>") {
        rows.push((
            "!<command>".to_owned(),
            "Run a shell command through the server".to_owned(),
        ));
    }
    rows.push(("//<text>".to_owned(), "Send a literal slash".to_owned()));
    rows.push(("Keys".to_owned(), String::new()));
    for (label, description) in KEY_ROWS {
        if unavailable.keys.iter().any(|key| label.starts_with(key)) {
            continue;
        }
        rows.push(((*label).to_owned(), (*description).to_owned()));
    }
    for key in unavailable.keys {
        rows.push(((*key).to_owned(), UNAVAILABLE.to_owned()));
    }
    rows
}

/// Whether a reported command catalog offers permission cycling.
///
/// A loaded, non-empty catalog that names no `permissions` command
/// means the harness does not offer the cycle, so neither the key nor
/// its help row may advertise it. An unloaded or empty catalog says
/// nothing either way and stays permissive: dispatch then surfaces
/// the daemon's own refusal instead of a guessed gate.
#[must_use]
pub(crate) fn permissions_cycle_offered(commands: Option<&[CommandInfo]>) -> bool {
    match commands {
        Some(list) if !list.is_empty() => list.iter().any(|command| command.name == "permissions"),
        _ => true,
    }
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
        let rows = rows(
            &server,
            &super::Unavailable {
                commands: &[],
                keys: &[],
            },
        );
        for command in LocalCommand::ALL {
            let label = format!("/{}", command.name());
            assert!(
                rows.iter().any(|(row_label, _)| row_label == &label),
                "help rows missing {label}"
            );
        }
        assert!(rows.iter().any(|(label, _)| label == "/goal"));
        for extension in [
            "/clear",
            "/reconnect",
            "/reload",
            "/restart",
            "/archive",
            "/unarchive",
            "/delete",
            "/mcp",
            "/skills",
        ] {
            assert!(
                rows.iter().any(|(label, _)| label == extension),
                "help rows missing {extension}"
            );
        }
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

    #[test]
    fn no_help_row_advertises_the_unbound_f5_key() {
        // G4: no `KeyCode::F(5)` arm exists in the shell input router
        // (src/app/shell/input.rs and its update leaves), so an F5 row
        // advertised a key that does nothing.
        let rows = rows(
            &[],
            &super::Unavailable {
                commands: &[],
                keys: &[],
            },
        );
        assert!(
            !rows
                .iter()
                .any(|(label, _)| label.split(" / ").any(|key| key == "F5")),
            "no row may list the unbound F5 key: {rows:?}"
        );
    }

    #[test]
    fn permission_cycling_is_offered_only_when_the_catalog_says_so() {
        let command = |name: &str| CommandInfo {
            name: name.to_owned(),
            description: None,
        };
        assert!(
            super::permissions_cycle_offered(None),
            "unloaded says nothing"
        );
        assert!(
            super::permissions_cycle_offered(Some(&[])),
            "empty says nothing"
        );
        assert!(super::permissions_cycle_offered(Some(&[command(
            "permissions"
        )])));
        assert!(!super::permissions_cycle_offered(Some(&[command("model")])));
        // The shell row is harness-neutral: it runs through whichever
        // server is attached, not through one named harness.
        let rows = rows(
            &[],
            &super::Unavailable {
                commands: &[],
                keys: &[],
            },
        );
        let (_, description) = rows
            .iter()
            .find(|(label, _)| label == "!<command>")
            .expect("the shell row is listed");
        assert_eq!(description, "Run a shell command through the server");
    }
    #[test]
    fn unavailable_commands_and_keys_carry_a_one_line_reason() {
        let rows = rows(
            &[],
            &super::Unavailable {
                commands: &["queue", "rewind"],
                keys: &["F12", "Alt+E"],
            },
        );
        for label in ["/queue", "/rewind"] {
            let (_, description) = rows
                .iter()
                .find(|(row_label, _)| row_label == label)
                .expect("the hidden command stays listed with its reason");
            assert_eq!(description, "Unavailable on this harness", "{label}");
        }
        assert!(
            !rows.iter().any(|(label, description)| label == "F12"
                && description == "Review jobs and shell output"),
            "the advertised jobs key is hidden: {rows:?}"
        );
        assert!(
            rows.iter().any(|(label, description)| label == "F12"
                && description == "Unavailable on this harness"),
            "the jobs key carries its reason: {rows:?}"
        );
        assert!(
            rows.iter().any(|(label, description)| label == "Alt+E"
                && description == "Unavailable on this harness"),
            "the effort key carries its reason: {rows:?}"
        );
        // Supported rows keep their ordinary descriptions.
        assert!(
            rows.iter()
                .any(|(label, description)| label == "/model" && !description.is_empty()),
            "/model is untouched: {rows:?}"
        );
    }
}
