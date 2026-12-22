//! Session-list keys and the conversation/overview switch.
//!
//! The leaf updates its domains and reports the one shell-level action it
//! cannot take itself: opening a session.

use crate::app::catalog::Catalog;
use crate::app::conversation::Conversation;
use crate::app::dispatches::Dispatches;
use crate::app::overview::Overview;
use crate::app::screen::Screen;

use crate::app::shell::effects::Effects;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use identity::LocationKey;
use identity::ServerId;

use crate::app::dispatches::SettlingKind;
use crate::app::screen::Route;
use crate::catalog::CatalogKind;
use crate::editor::Editor;
use crate::service::ClientService;
use crate::session_overview::OverviewAction;

use super::super::create_baseline_from;
use super::super::NewDraft;
use crate::app::dispatches::Settling;

/// What a key asks the shell to do after the leaf has updated its domains.
pub(in crate::app::shell) enum OverviewOutcome {
    /// Nothing beyond the domain updates.
    Handled,
    /// Open this session, then forget the parent stack.
    Open(identity::SessionKey),
}

// Ten explicit domains beat one borrowed bag; the router passes each.
#[expect(
    clippy::too_many_arguments,
    reason = "overview_key takes one explicit borrow per domain; a single borrowed bag would hide which domains it touches"
)]
pub(in crate::app::shell) async fn overview_key(
    overview: &mut Overview,
    conversation: &mut Conversation,
    screen: &mut Screen,
    catalog: &mut Catalog,
    dispatches: &mut Dispatches,
    service: &mut ClientService,
    effects: &mut Effects,
    server: ServerId,
    location: &LocationKey,
    key: KeyEvent,
) -> Result<OverviewOutcome> {
    catalog.sync_new_location(overview, screen, service);
    if overview.searching {
        search_key(overview, key);
        return Ok(OverviewOutcome::Handled);
    }
    if !overview.focused
        && key.code == KeyCode::Char('/')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        overview.searching = true;
        return Ok(OverviewOutcome::Handled);
    }
    if !dispatches.creating() {
        let modifiers = key.modifiers;
        match key.code {
            KeyCode::BackTab => {
                let backwards = modifiers.contains(KeyModifiers::ALT);
                return catalog
                    .cycle_new_agent(overview, if backwards { -1 } else { 1 })
                    .map(|()| OverviewOutcome::Handled);
            }
            KeyCode::Tab if modifiers.contains(KeyModifiers::SHIFT) => {
                return catalog
                    .cycle_new_agent(overview, 1)
                    .map(|()| OverviewOutcome::Handled);
            }
            KeyCode::Char('p') if modifiers.contains(KeyModifiers::ALT) => {
                return catalog
                    .open_new_catalog(screen, overview, CatalogKind::Model)
                    .map(|()| OverviewOutcome::Handled);
            }
            KeyCode::Char('e') if modifiers.contains(KeyModifiers::ALT) => {
                let backwards = modifiers.contains(KeyModifiers::SHIFT);
                return catalog
                    .cycle_new_effort(overview, if backwards { -1 } else { 1 })
                    .map(|()| OverviewOutcome::Handled);
            }
            _ => {}
        }
    }
    if key.code == KeyCode::Tab {
        overview.focused = !overview.focused;
        return Ok(OverviewOutcome::Handled);
    }
    if dispatches.creating() {
        return Ok(OverviewOutcome::Handled);
    }
    let send_prompt = overview.focused
        && key.code == KeyCode::Enter
        && !key.modifiers.contains(KeyModifiers::SHIFT)
        && !overview.editor.text().trim().is_empty();
    if key.code == KeyCode::F(7) || send_prompt {
        conversation.initial = None;
        let (location, server) = overview
            .project
            .as_ref()
            .map_or((location, server), |(directory, owner)| (directory, *owner));
        anyhow::ensure!(
            catalog.new_snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.server == server && snapshot.status == runtime::ConnectionStatus::Ready
            }),
            "The selected server is not ready"
        );
        let model = catalog.new_model_for_create(location)?;
        let agent = catalog.new_choice.agent.clone();
        let draft = send_prompt.then(|| NewDraft {
            target: (location.clone(), server),
            text: overview.editor.text().to_owned(),
            revision: overview.revision,
            literal: overview.literal,
        });
        let prepared = service
            .coordinator_mut()
            .prepare_create_session(server, location.clone(), model, None)?
            .with_agent(agent);
        let intent = prepared.navigation_intent().clone();
        catalog.pending_unknown_create = None;
        // Baseline for an Unknown outcome: sessions already listed
        // at this target are not the one this dispatch may have made.
        catalog.create_baseline = Some(create_baseline_from(
            service.snapshot(server).as_deref(),
            location,
        )?);
        dispatches.set_creating(true);
        let task = effects.create_session(
            prepared.dispatch(),
            intent,
            draft,
            super::super::CreateFollow::default(),
        );
        dispatches.track(
            task.id(),
            Settling {
                session: None,
                kind: SettlingKind::Creating,
            },
        );
        return Ok(OverviewOutcome::Handled);
    }
    if overview.focused {
        match key.code {
            // `← overview`: leave the blank new session for the list.
            KeyCode::Left | KeyCode::Esc | KeyCode::Up
                if screen.fresh && overview.editor.text().is_empty() =>
            {
                screen.fresh = false;
                overview.focused = false;
            }
            KeyCode::Esc | KeyCode::Up if !screen.fresh => overview.focused = false,
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                overview.edit(|editor| editor.insert("\n"));
            }
            KeyCode::Backspace => {
                overview.edit(Editor::backspace);
            }
            KeyCode::Delete => {
                overview.edit(Editor::delete);
            }
            KeyCode::Left => {
                overview.editor.move_left();
            }
            KeyCode::Right => {
                overview.editor.move_right();
            }
            KeyCode::Home => {
                overview.editor.home();
            }
            KeyCode::End => {
                overview.editor.end();
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                overview.edit(|editor| editor.insert(character.encode_utf8(&mut [0; 4])));
            }
            _ => {}
        }
    } else if key.code == KeyCode::Esc && !overview.search.text().is_empty() {
        // The list stays filtered until its search is cleared; the next
        // Escape returns to the conversation.
        overview.search = Editor::new();
        overview.view.set_search("");
    } else if key.code == KeyCode::Esc && conversation.session.is_some() {
        screen.route = Route::Conversation;
    } else if let KeyCode::Char(character) = key.code {
        if !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            overview.focused = true;
            overview.edit(|editor| editor.insert(character.encode_utf8(&mut [0; 4])));
        }
    } else {
        match overview.view.handle_key(key) {
            OverviewAction::Moved => adopt_selected_project(overview),
            OverviewAction::Open(selection) => {
                conversation.initial = None;
                return Ok(OverviewOutcome::Open(selection.session().clone()));
            }
            _ => {}
        }
    }
    Ok(OverviewOutcome::Handled)
}

/// Aims the new-session prompt at the selected row's directory, unless a
/// prompt is already being written for another one.
pub(in crate::app::shell) fn adopt_selected_project(overview: &mut Overview) {
    if overview.editor.text().is_empty() {
        overview.project = overview
            .view
            .selected_location()
            .map(|(location, server)| (location.clone(), server));
    }
}

/// Pushes the search editor's text into the filtered overview.
fn sync_search(overview: &mut Overview) {
    let query = overview.search.text().to_owned();
    overview.view.set_search(&query);
}

/// Edits the search query while the overview's bottom input is in search
/// mode. Up and Down still move the list selection; Enter keeps the query
/// and Escape clears it.
fn search_key(overview: &mut Overview, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            overview.search = Editor::new();
            overview.searching = false;
            sync_search(overview);
        }
        KeyCode::Enter => overview.searching = false,
        KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
            overview.view.handle_key(key);
        }
        KeyCode::Backspace => {
            overview.search.backspace();
            sync_search(overview);
        }
        KeyCode::Delete => {
            overview.search.delete();
            sync_search(overview);
        }
        KeyCode::Left => {
            overview.search.move_left();
        }
        KeyCode::Right => {
            overview.search.move_right();
        }
        KeyCode::Home => {
            overview.search.home();
        }
        KeyCode::End => {
            overview.search.end();
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            overview.search.insert(character.encode_utf8(&mut [0; 4]));
            sync_search(overview);
        }
        _ => {}
    }
}

/// F2 switches between the conversation and the session list.
pub(in crate::app::shell) fn toggle_overview(
    screen: &mut Screen,
    conversation: &mut Conversation,
    overview: &mut Overview,
    service: &mut ClientService,
) {
    conversation.initial = None;
    screen.fresh = false;
    let _ = service.coordinator_mut().invalidate_navigation();
    screen.route = if matches!(screen.route, Route::Overview) && conversation.session.is_some() {
        Route::Conversation
    } else {
        if let Some(session) = &conversation.session {
            overview.view.select_session(session);
        }
        Route::Overview
    };
}

#[cfg(test)]
mod tests {
    use super::search_key;
    use crate::app::overview::Overview;
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;

    fn press(overview: &mut Overview, code: KeyCode) {
        search_key(overview, KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn search_key_edits_the_query_and_escape_clears_it() {
        let mut overview = Overview::new(false);
        overview.searching = true;
        for character in ['a', 'b', 'c'] {
            press(&mut overview, KeyCode::Char(character));
        }
        assert_eq!(overview.search.text(), "abc");
        press(&mut overview, KeyCode::Backspace);
        assert_eq!(overview.search.text(), "ab");
        press(&mut overview, KeyCode::Esc);
        assert!(!overview.searching, "escape leaves search");
        assert_eq!(overview.search.text(), "", "escape clears the query");
    }
}
