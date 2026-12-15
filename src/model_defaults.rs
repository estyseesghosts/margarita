//! Grammar and stored-record helpers for `/model default`.
//!
//! The original frontend accepts `show`, `set` and `clear` with an optional
//! `user` or `project` scope; the default action is `show` and the default
//! scope is the application-wide (`user`) pin. Pins use the shared
//! [`client_core::model_choice`] records, never a Margarita-only format.

use client_core::model_choice::PinRecord;
use client_core::model_choice::PinScope;
use client_core::SessionPreference;
use harness_api::ModelRef;
use identity::ServerId;

/// Where `/model default` reads or writes a pin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefaultScope {
    /// Every project without its own pin.
    User,
    /// This server and directory.
    Project,
}

impl DefaultScope {
    /// The words used in notices.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::User => "all projects",
            Self::Project => "this project",
        }
    }
}

/// What `/model default` was asked to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ModelDefaultAction {
    /// Show the effective choice and any stored pins.
    Show,
    /// Pin the open session's confirmed model.
    Set(DefaultScope),
    /// Remove one stored pin.
    Clear(DefaultScope),
}

/// Parses the arguments after `default`.
///
/// Returns `None` for a malformed request so the caller can show usage
/// instead of guessing a scope or action.
pub(crate) fn parse(arguments: &str) -> Option<ModelDefaultAction> {
    let mut words = arguments.split_whitespace();
    let action = words.next().unwrap_or("show");
    let scope = words.next();
    if words.next().is_some() {
        return None;
    }
    let scope = match scope {
        None | Some("user") => DefaultScope::User,
        Some("project") => DefaultScope::Project,
        Some(_) => return None,
    };
    match action {
        "show" => Some(ModelDefaultAction::Show),
        "set" => Some(ModelDefaultAction::Set(scope)),
        "clear" => Some(ModelDefaultAction::Clear(scope)),
        _ => None,
    }
}

/// The preference key of `scope` on `server` in `location`.
pub(crate) fn key(scope: DefaultScope, server: ServerId, location: &str) -> String {
    match scope {
        DefaultScope::User => PinScope::Application.key(),
        DefaultScope::Project => PinScope::Project {
            server,
            location: location.to_owned(),
        }
        .key(),
    }
}

/// Reads a pin, including records from before revisions were stored.
/// Test-only since the new-session path moved to decode_for_new_session,
/// which keeps corruption distinct from absence.
#[cfg(test)]
pub(crate) fn decode(stored: Option<&str>) -> Option<SessionPreference> {
    stored
        .and_then(PinRecord::decode)
        .and_then(|record| record.value)
}

/// What one stored slot holds, kept apart so corruption is not read as
/// the absence of a pin.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DecodedPin {
    /// Nothing stored, or a cleared tombstone.
    Absent,
    /// A readable pin.
    Pinned(SessionPreference),
    /// A stored record that does not decode. Clear can remove it.
    Unreadable,
}

/// Reads a pin for the new-session defaults path.
///
/// A corrupt record is an error there, never an absent pin: reading it
/// as absent would silently fall through to a wider scope's pin. The
/// named scope is the word the clear grammar takes (`project`/`user`).
pub(crate) fn decode_for_new_session(
    stored: Option<&str>,
    scope_word: &str,
) -> Result<Option<SessionPreference>, String> {
    match decode_state(stored) {
        DecodedPin::Absent => Ok(None),
        DecodedPin::Pinned(preference) => Ok(Some(preference)),
        DecodedPin::Unreadable => Err(format!(
            "the {scope_word} model default pin is unreadable; clear it with /model default clear {scope_word}"
        )),
    }
}

/// Reads a pin as a tri-state, including pre-revision records.
pub(crate) fn decode_state(stored: Option<&str>) -> DecodedPin {
    let Some(stored) = stored else {
        return DecodedPin::Absent;
    };
    match PinRecord::decode(stored) {
        Some(record) => record.value.map_or(DecodedPin::Absent, DecodedPin::Pinned),
        None => DecodedPin::Unreadable,
    }
}

/// A cleared-pin tombstone record, for replacing an unreadable slot.
/// A normal clear cannot do this: the shared writer treats an
/// undecodable record as already clear and writes nothing.
pub(crate) fn cleared_record() -> String {
    "{\"revision\":1,\"value\":null}".to_owned()
}

/// The provider-qualified spelling used in notices.
pub(crate) fn format_model(model: &ModelRef) -> String {
    match &model.variant {
        Some(variant) => format!("{}/{}#{variant}", model.provider_id, model.id),
        None => format!("{}/{}", model.provider_id, model.id),
    }
}

#[cfg(test)]
mod tests {
    use super::cleared_record;
    use super::decode_for_new_session;
    use super::decode_state;
    use super::format_model;
    use super::parse;
    use super::DecodedPin;
    use super::DefaultScope;
    use super::ModelDefaultAction;
    use harness_api::ModelRef;

    #[test]
    fn the_default_action_and_scope_match_the_reference_grammar() {
        assert_eq!(parse(""), Some(ModelDefaultAction::Show));
        assert_eq!(parse("show"), Some(ModelDefaultAction::Show));
        assert_eq!(parse("project"), None);
        assert_eq!(parse("show project"), Some(ModelDefaultAction::Show));
        assert_eq!(
            parse("set"),
            Some(ModelDefaultAction::Set(DefaultScope::User))
        );
        assert_eq!(
            parse("set project"),
            Some(ModelDefaultAction::Set(DefaultScope::Project))
        );
        assert_eq!(
            parse("clear user"),
            Some(ModelDefaultAction::Clear(DefaultScope::User))
        );
    }

    #[test]
    fn malformed_actions_scopes_and_trailing_words_are_refused() {
        assert_eq!(parse("set somewhere"), None);
        assert_eq!(parse("set project now"), None);
        assert_eq!(parse("remove"), None);
        assert_eq!(parse("  "), Some(ModelDefaultAction::Show));
    }

    #[test]
    fn corrupt_records_are_distinct_from_no_pin() {
        assert_eq!(decode_state(None), DecodedPin::Absent);
        assert_eq!(decode_state(Some("{not json")), DecodedPin::Unreadable);
        assert_eq!(
            decode_state(Some(&cleared_record())),
            DecodedPin::Absent,
            "the record that replaces corruption reads as cleared"
        );
        let preference = client_core::SessionPreference {
            model: Some(ModelRef {
                id: "deepseek-4.1".to_owned(),
                provider_id: "opencode".to_owned(),
                variant: None,
            }),
            agent: None,
        };
        let stored = client_core::model_choice::write_pin(None, Some(preference.clone()))
            .expect("a pin record is written");
        assert_eq!(decode_state(Some(&stored)), DecodedPin::Pinned(preference));
    }
    #[test]
    fn corrupt_pins_are_errors_not_absent_pins_for_new_sessions() {
        assert_eq!(decode_for_new_session(None, "project"), Ok(None));
        let error = decode_for_new_session(Some("{not json"), "project")
            .expect_err("a corrupt project pin must not read as absent");
        assert!(
            error.contains("project"),
            "the error names its scope: {error}"
        );
        assert!(error.contains("/model default clear project"), "{error}");
        let preference = client_core::SessionPreference {
            model: Some(ModelRef {
                id: "deepseek-4.1".to_owned(),
                provider_id: "opencode".to_owned(),
                variant: None,
            }),
            agent: None,
        };
        let stored = client_core::model_choice::write_pin(None, Some(preference.clone()))
            .expect("a pin record is written");
        assert_eq!(
            decode_for_new_session(Some(&stored), "user"),
            Ok(Some(preference))
        );
    }
    #[test]
    fn a_pin_notice_names_the_provider_and_variant() {
        let model = ModelRef {
            id: "deepseek-4.1".to_owned(),
            provider_id: "opencode".to_owned(),
            variant: Some("high".to_owned()),
        };
        assert_eq!(format_model(&model), "opencode/deepseek-4.1#high");
        let base = ModelRef {
            variant: None,
            ..model
        };
        assert_eq!(format_model(&base), "opencode/deepseek-4.1");
    }
}
