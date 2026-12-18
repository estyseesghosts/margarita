//! Session keys: prompt history and transcript find.
//!
//! These are functions over the domains they read rather than methods on the
//! whole application: history touches the composer, the conversation and the
//! draft-save schedule; find touches the screen, the transcript and the notice.

use crate::app::composer::Composer;
use crate::app::conversation::Conversation;
use crate::app::notice::Notice;
use crate::app::persistence::Persistence;
use crate::app::screen::Screen;
use margarita_transcript::Direction;

/// Whether history paging moves to older or to the newest entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Older,
    Newest,
}

/// Walks the open session's prompt history in its draft.
pub(in crate::app::shell) fn history(
    composer: &mut Composer,
    conversation: &mut Conversation,
    persistence: &mut Persistence,
    older: Page,
) {
    let older = older == Page::Older;
    let Some(session) = conversation.session.clone() else {
        return;
    };
    let mut changed = false;
    if let Some(draft) = composer.drafts.get_mut(&session) {
        let active = conversation
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.active.as_ref())
            .filter(|active| active.key == session);
        let history = draft.history.get_or_insert_with(|| {
            let input = active
                .into_iter()
                .flat_map(|active| active.items.iter().rev())
                .filter(|item| {
                    item.kind == projection::ItemKind::UserText && !item.body.trim().is_empty()
                })
                .take(100)
                .map(|item| item.body.clone());
            let mut entries = input.collect::<Vec<_>>();
            entries.reverse();
            client_core::PromptHistory::new(entries)
        });
        let next = if older {
            history.back(draft.editor.text())
        } else if history.is_browsing(draft.editor.text()) {
            history.forward()
        } else {
            None
        };
        if let Some(text) = next {
            draft.editor.set_text(text);
            draft.revision = draft.revision.wrapping_add(1);
            changed = true;
        }
    }
    if changed {
        persistence.schedule(session);
    }
}

/// Which way the find overlay steps from the current match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FindDirection {
    Backward,
    Forward,
}

/// Repeats the last transcript search, forward or backward.
pub(in crate::app::shell) fn find(
    screen: &Screen,
    conversation: &mut Conversation,
    notice: &mut Notice,
    reverse: FindDirection,
) {
    let reverse = reverse == FindDirection::Backward;
    if screen.search.trim().is_empty() {
        return;
    }
    if conversation.transcript.find_next(
        &screen.search,
        if reverse {
            Direction::Backward
        } else {
            Direction::Forward
        },
    ) {
        notice.clear();
    } else {
        *notice = Notice::info(format!("No match in loaded transcript · {}", screen.search));
    }
}
