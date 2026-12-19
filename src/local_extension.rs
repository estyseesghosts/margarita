//! Recognized local-command forms that the shared parser cannot express.
//!
//! `client_core::LocalCommand` reserves `/model`, `/effort` and `/diff`, but
//! its argument grammar rejects `default`, a bare effort, and `turn`. These
//! frontend forms are recognized here before the shared classifier so they are
//! handled locally rather than being sent to the model as prose.

use crate::model_defaults::parse as parse_model_default;
use crate::model_defaults::ModelDefaultAction;

/// A local-command form handled by Margarita itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LocalExtension {
    /// `/model default ...`; `None` means the options were malformed.
    ModelDefault(Option<ModelDefaultAction>),
    /// A bare `/effort`, opening the model's variant rows.
    Effort,
    /// `/diff turn`, scoped to the newest user message.
    DiffTurn,
    /// `/diff working` or `/diff all`, dispatched as the server's
    /// `diff` command with that argument.
    DiffScope(String),
    /// `/diff <other>`, answered with the usage line.
    DiffUnknown,
    /// `/compact <arguments>`: focus text plus optional `--from` /
    /// `--to` sequence bounds, matching the daemon's compact grammar.
    /// The raw argument text is forwarded and the daemon parses it
    /// authoritatively; `compact_arguments_valid` screens the
    /// malformed shapes the daemon would only warn about.
    CompactArgs(String),
    /// `/children`, switching to a child session of this one.
    Children,
    /// `/parent`, returning from a viewed child to its parent.
    Parent,
    /// `/attach <session-id-prefix>`, resuming by unique prefix.
    Attach(String),
    /// `/info`, the session's basic facts from the snapshot.
    Info,
    /// A bare `/revert`, opening the history-only turn picker.
    Revert,
    /// `/undo [N]`, dispatched as the server's undo command with the
    /// arguments (possibly empty) that followed the name.
    Undo(String),
    /// `/redo`, dispatched as the server's redo command.
    Redo(String),
    /// `/clear`: a new session in this directory with these settings.
    Clear,
    /// `/archive`: archive the open session.
    Archive,
    /// `/unarchive`: restore the open session from the archive.
    Unarchive,
    /// `/delete`: delete the open session, after a confirmation.
    Delete,
    /// `/reconnect`: replaces the connection to this session's server.
    Reconnect,
    /// `/reload`: asks this session's server to re-read its
    /// configuration. The runtime reconciles from a successful reload; a
    /// refusal names its reason and an unknown outcome stays unknown,
    /// never success.
    Reload,
    /// `/restart`: restarts the service behind this session's server. An
    /// external server refuses with the owner-naming reason; a service
    /// this client owns restarts through the same command.
    Restart,
    /// `/permissions <arguments>`, dispatched as the server's
    /// permissions command with the arguments (possibly empty) that
    /// followed the name. Forwarded verbatim so the daemon parses
    /// `cycle`, `auto`, `readonly`, `always` and its other modes
    /// authoritatively, even before the command catalog loads.
    Permissions(String),
    /// `/btw <question>`: a transient side question that is not a turn.
    Btw(String),
    /// `/import <path>`: recognized so a path is never sent to the model as
    /// prose, though this build has no document reader to import with.
    Import(String),
    /// `/mcp`: manage this location's MCP servers from the overlay.
    Mcp,
    /// `/skills`: list skills, read their files and activate one.
    Skills,
}

/// The extension commands not already named by a shared
/// `LocalCommand`, as `(name, description)` rows for help and completion.
pub(crate) const CATALOG: &[(&str, &str)] = &[
    ("archive", "Archive the open session"),
    ("btw", "Pose a side question without starting a turn"),
    ("attach", "Resume a session by its unique id prefix"),
    ("children", "Switch to a child session"),
    ("clear", "Start a new session here with the same settings"),
    ("delete", "Delete the open session, after a confirmation"),
    ("info", "Show the open session's basic facts"),
    ("mcp", "Manage MCP servers"),
    ("skills", "List, read and activate skills"),
    ("parent", "Return from a viewed child to its parent"),
    (
        "permissions",
        "Change the permission mode through the server",
    ),
    ("reconnect", "Reconnect to this session's server"),
    ("redo", "Replay the last undone change"),
    ("reload", "Reload the server's configuration"),
    ("restart", "Restart the server process"),
    ("unarchive", "Restore the open session from the archive"),
    ("undo", "Undo the last change"),
];
/// Recognizes an extension form. Anything else returns `None` and follows the
/// shared classifier, including literal `//` prompts.
pub(crate) fn parse(input: &str) -> Option<LocalExtension> {
    let trimmed = input.trim();
    if trimmed == "/effort" {
        return Some(LocalExtension::Effort);
    }
    // The shared classifier gates both `/rewind` and `/revert` on
    // `Feature::Rewind`. Codex advertises `HistoryRevert` instead, so `/revert`
    // is intercepted here and checked against the operation it performs.
    if trimmed == "/revert" {
        return Some(LocalExtension::Revert);
    }
    if trimmed == "/children" {
        return Some(LocalExtension::Children);
    }
    if trimmed == "/parent" {
        return Some(LocalExtension::Parent);
    }
    if trimmed == "/info" {
        return Some(LocalExtension::Info);
    }
    if trimmed == "/clear" {
        return Some(LocalExtension::Clear);
    }
    if trimmed == "/reconnect" {
        return Some(LocalExtension::Reconnect);
    }
    if trimmed == "/reload" {
        return Some(LocalExtension::Reload);
    }
    if trimmed == "/restart" {
        return Some(LocalExtension::Restart);
    }
    if trimmed == "/archive" {
        return Some(LocalExtension::Archive);
    }
    if trimmed == "/unarchive" {
        return Some(LocalExtension::Unarchive);
    }
    if trimmed == "/delete" {
        return Some(LocalExtension::Delete);
    }
    if trimmed == "/mcp" {
        return Some(LocalExtension::Mcp);
    }
    if trimmed == "/skills" {
        return Some(LocalExtension::Skills);
    }
    let mut words = trimmed.split_whitespace();
    let command = words.next()?;
    let rest = trimmed[command.len()..].trim();
    match command {
        "/btw" => Some(LocalExtension::Btw(rest.to_owned())),
        "/import" => Some(LocalExtension::Import(rest.to_owned())),
        "/undo" => Some(LocalExtension::Undo(rest.to_owned())),
        "/redo" => Some(LocalExtension::Redo(rest.to_owned())),
        "/permissions" => Some(LocalExtension::Permissions(rest.to_owned())),
        // A bare `/diff` keeps the shared path, which the server reads as its newest turn.
        "/diff" if rest == "turn" => Some(LocalExtension::DiffTurn),
        "/diff" if rest == "working" || rest == "all" => {
            Some(LocalExtension::DiffScope(rest.to_owned()))
        }
        "/diff" if !rest.is_empty() => Some(LocalExtension::DiffUnknown),
        "/compact" if !rest.is_empty() => Some(LocalExtension::CompactArgs(rest.to_owned())),
        "/attach" => Some(LocalExtension::Attach(rest.to_owned())),
        "/model" if rest.split_whitespace().next() == Some("default") => {
            let arguments = rest["default".len()..].trim();
            Some(LocalExtension::ModelDefault(parse_model_default(arguments)))
        }
        _ => None,
    }
}

/// Whether `/undo` arguments screen clean before dispatch: empty
/// (one turn) or a single non-zero decimal count, matching the
/// daemon's checkpoints turn-index grammar. Anything else is
/// refused here with a usage line rather than dispatched.
pub(crate) fn undo_arguments_valid(arguments: &str) -> bool {
    arguments.is_empty()
        || (arguments.bytes().all(|byte| byte.is_ascii_digit())
            && arguments.bytes().any(|byte| byte != b'0'))
}

/// Whether `/redo` arguments screen clean before dispatch: redo
/// replays the last undo and takes no arguments at all.
pub(crate) fn redo_arguments_valid(arguments: &str) -> bool {
    arguments.is_empty()
}

/// Whether `/compact` arguments screen clean before dispatch. Mirrors
/// the daemon's grammar: the first `--from` and `--to` each take the
/// next token, which must be a sequence number; every other token is
/// focus text. A malformed bound is refused here with a usage line
/// rather than dispatched to a warning.
pub(crate) fn compact_arguments_valid(arguments: &str) -> bool {
    let mut tokens = arguments.split_whitespace();
    let mut seen_from = false;
    let mut seen_to = false;
    while let Some(token) = tokens.next() {
        let seen = match token {
            "--from" => &mut seen_from,
            "--to" => &mut seen_to,
            _ => continue,
        };
        if *seen {
            // A duplicate flag still consumes its value token, so
            // the value is never rescanned as a flag or focus text.
            if tokens.next().is_none() {
                return false;
            }
            continue;
        }
        *seen = true;
        let Some(value) = tokens.next() else {
            return false;
        };
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
    }
    true
}
#[cfg(test)]
mod tests {
    use super::parse;
    use super::LocalExtension;
    use crate::model_defaults::DefaultScope;
    use crate::model_defaults::ModelDefaultAction;

    #[test]
    fn the_frontend_forms_are_recognized_with_their_arguments() {
        assert_eq!(
            parse("/model default set project"),
            Some(LocalExtension::ModelDefault(Some(ModelDefaultAction::Set(
                DefaultScope::Project
            ))))
        );
        assert_eq!(
            parse("  /model   default   clear  "),
            Some(LocalExtension::ModelDefault(Some(
                ModelDefaultAction::Clear(DefaultScope::User)
            )))
        );
        assert_eq!(
            parse("/model default nonsense"),
            Some(LocalExtension::ModelDefault(None))
        );
        assert_eq!(parse("/effort"), Some(LocalExtension::Effort));
        assert_eq!(parse(" /effort  "), Some(LocalExtension::Effort));
        assert_eq!(parse("/diff turn"), Some(LocalExtension::DiffTurn));
        assert_eq!(
            parse("/diff working"),
            Some(LocalExtension::DiffScope("working".to_owned()))
        );
        assert_eq!(
            parse("  /diff  all "),
            Some(LocalExtension::DiffScope("all".to_owned()))
        );
        assert_eq!(parse("/diff session"), Some(LocalExtension::DiffUnknown));
        assert_eq!(parse("/diff turn now"), Some(LocalExtension::DiffUnknown));
        assert_eq!(
            parse("/compact --from 3 focus on the parser"),
            Some(LocalExtension::CompactArgs(
                "--from 3 focus on the parser".to_owned()
            ))
        );
        assert_eq!(
            parse("/compact focus only"),
            Some(LocalExtension::CompactArgs("focus only".to_owned()))
        );
        assert!(super::compact_arguments_valid("--from 3 --to 9 the parser"));
        assert!(super::compact_arguments_valid("the parser"));
        assert!(super::compact_arguments_valid("--verbose stuff"));
        assert!(!super::compact_arguments_valid("--from"));
        assert!(!super::compact_arguments_valid("--from soon"));
        assert!(!super::compact_arguments_valid("--to 9x"));
        assert!(super::compact_arguments_valid("--from 3 --from 4 focus"));
        assert!(!super::compact_arguments_valid("--from 3 --from"));
        assert!(super::compact_arguments_valid(
            "--from 3 --from --to 9 focus"
        ));
        assert_eq!(
            parse("/btw what is two plus two?"),
            Some(LocalExtension::Btw("what is two plus two?".to_owned()))
        );
        assert_eq!(parse(" /btw "), Some(LocalExtension::Btw(String::new())));
        assert_eq!(parse("/btwfoo"), None, "a prefix is not the command");
        assert_eq!(
            parse("/import /tmp/session.json"),
            Some(LocalExtension::Import("/tmp/session.json".to_owned()))
        );
        assert_eq!(
            parse("/import"),
            Some(LocalExtension::Import(String::new()))
        );
        assert_eq!(parse("/imported"), None, "a prefix is not the command");
        assert_eq!(parse("/children"), Some(LocalExtension::Children));
        assert_eq!(parse("/parent"), Some(LocalExtension::Parent));
        assert_eq!(parse("/info"), Some(LocalExtension::Info));
        assert_eq!(
            parse("/attach ses_ab"),
            Some(LocalExtension::Attach("ses_ab".to_owned()))
        );
        assert_eq!(
            parse("/attach"),
            Some(LocalExtension::Attach(String::new()))
        );
        assert_eq!(parse("/revert"), Some(LocalExtension::Revert));
        assert_eq!(parse("/rewind"), None);
        assert_eq!(parse("/clear"), Some(LocalExtension::Clear));
        assert_eq!(parse(" /reconnect "), Some(LocalExtension::Reconnect));
        assert_eq!(parse("/clear now"), None, "no arguments follow /clear");
        assert_eq!(parse("/reconnect now"), None);
        assert_eq!(parse("/reload"), Some(LocalExtension::Reload));
        assert_eq!(parse(" /restart "), Some(LocalExtension::Restart));
        assert_eq!(parse("/reload now"), None, "no arguments follow /reload");
        assert_eq!(parse("/restart now"), None);
        assert_eq!(parse("/archive"), Some(LocalExtension::Archive));
        assert_eq!(parse(" /unarchive "), Some(LocalExtension::Unarchive));
        assert_eq!(parse("/delete"), Some(LocalExtension::Delete));
        assert_eq!(parse("/delete now"), None, "no arguments follow /delete");
        assert_eq!(parse("/undo"), Some(LocalExtension::Undo(String::new())));
        assert_eq!(
            parse("  /undo   2  "),
            Some(LocalExtension::Undo("2".to_owned()))
        );
        assert_eq!(parse("/redo"), Some(LocalExtension::Redo(String::new())));
        assert_eq!(parse("/undone"), None);
        assert_eq!(parse("/redone"), None);
        assert!(super::undo_arguments_valid(""));
        assert!(super::undo_arguments_valid("2"));
        assert!(super::undo_arguments_valid("007"));
        assert!(!super::undo_arguments_valid("0"));
        assert!(!super::undo_arguments_valid("00"));
        assert!(!super::undo_arguments_valid("soon"));
        assert!(!super::undo_arguments_valid("2 now"));
        assert!(!super::undo_arguments_valid("-1"));
        assert!(super::redo_arguments_valid(""));
        assert!(!super::redo_arguments_valid("now"));
        assert_eq!(
            parse("/undo soon"),
            Some(LocalExtension::Undo("soon".to_owned()))
        );
        assert_eq!(
            parse("/redo now"),
            Some(LocalExtension::Redo("now".to_owned()))
        );
    }

    #[test]
    fn the_management_overlays_open_from_bare_commands() {
        assert_eq!(parse("/mcp"), Some(LocalExtension::Mcp));
        assert_eq!(parse(" /skills "), Some(LocalExtension::Skills));
        assert_eq!(parse("/mcp now"), None, "no arguments follow /mcp");
        assert_eq!(parse("/skills now"), None, "no arguments follow /skills");
        assert_eq!(parse("/mcpx"), None);
        assert_eq!(parse("/skill"), None);
    }

    #[test]
    fn permissions_arguments_are_forwarded_verbatim() {
        assert_eq!(
            parse("/permissions cycle"),
            Some(LocalExtension::Permissions("cycle".to_owned()))
        );
        assert_eq!(
            parse("  /permissions   auto "),
            Some(LocalExtension::Permissions("auto".to_owned()))
        );
        assert_eq!(
            parse("/permissions"),
            Some(LocalExtension::Permissions(String::new()))
        );
    }

    #[test]
    fn ordinary_and_literal_forms_are_left_to_the_shared_classifier() {
        assert_eq!(parse("/effort high"), None);
        assert_eq!(parse("/diff"), None);
        assert_eq!(parse("/compact"), None);
        assert_eq!(parse("/children now"), None);
        assert_eq!(parse("/parental"), None);
        assert_eq!(parse("/infox"), None);
        assert_eq!(parse("/model"), None);
        assert_eq!(parse("/rewind now"), None);
        assert_eq!(parse("/revert all"), None);
        assert_eq!(parse("/model opencode/deepseek-4.1"), None);
        assert_eq!(parse("//model default"), None);
        assert_eq!(parse("/modelling default"), None);
        assert_eq!(parse("model default"), None);
    }
}
