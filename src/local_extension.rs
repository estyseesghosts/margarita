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
    /// A bare `/revert`, opening the history-only turn picker.
    Revert,
    /// `/undo [N]`, dispatched as the server's undo command with the
    /// arguments (possibly empty) that followed the name.
    Undo(String),
    /// `/redo`, dispatched as the server's redo command.
    Redo(String),
}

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
    let mut words = trimmed.split_whitespace();
    let command = words.next()?;
    let rest = trimmed[command.len()..].trim();
    match command {
        "/undo" => Some(LocalExtension::Undo(rest.to_owned())),
        "/redo" => Some(LocalExtension::Redo(rest.to_owned())),
        "/diff" if rest == "turn" => Some(LocalExtension::DiffTurn),
        "/model" if rest.split_whitespace().next() == Some("default") => {
            let arguments = rest["default".len()..].trim();
            Some(LocalExtension::ModelDefault(parse_model_default(arguments)))
        }
        _ => None,
    }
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
        assert_eq!(parse("/revert"), Some(LocalExtension::Revert));
        assert_eq!(parse("/rewind"), None);
        assert_eq!(parse("/undo"), Some(LocalExtension::Undo(String::new())));
        assert_eq!(
            parse("  /undo   2  "),
            Some(LocalExtension::Undo("2".to_owned()))
        );
        assert_eq!(parse("/redo"), Some(LocalExtension::Redo(String::new())));
        assert_eq!(parse("/undone"), None);
        assert_eq!(parse("/redone"), None);
    }

    #[test]
    fn ordinary_and_literal_forms_are_left_to_the_shared_classifier() {
        assert_eq!(parse("/effort high"), None);
        assert_eq!(parse("/diff"), None);
        assert_eq!(parse("/diff session"), None);
        assert_eq!(parse("/model"), None);
        assert_eq!(parse("/rewind now"), None);
        assert_eq!(parse("/revert all"), None);
        assert_eq!(parse("/model opencode/deepseek-4.1"), None);
        assert_eq!(parse("//model default"), None);
        assert_eq!(parse("/modelling default"), None);
        assert_eq!(parse("model default"), None);
    }
}
