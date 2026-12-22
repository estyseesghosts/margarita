//! Presentation state for the pending-request inbox.
//!
//! The runtime publishes what each server is waiting for: permissions,
//! session forms and location-owned forms. This module owns what the reader
//! sees: the actionable list across sessions, which request is open, which
//! presentation dismissals are in force and the safe edits kept when a request
//! is dismissed. It never answers, refuses or cancels a request by itself.
//!
//! A dismissal is presentation-only. It is keyed by the exact request instance
//! (connection target plus request identity), so a replacement request from the
//! same session starts visible again. Reopening a dismissed request restores
//! the same local edits.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::time::Duration;
use std::time::Instant;

use identity::BindingRevision;
use identity::ConnectionEpoch;
use identity::FormId;
use identity::LocationKey;
use identity::PermissionId;
use identity::ServerId;
use identity::SessionKey;
use runtime::FormView;
use runtime::LocationFormView;
use runtime::PermissionView;
use runtime::SessionSummary;

use crate::question::QuestionView;

/// The presentation identity of one request instance.
///
/// The target is spelled as its parts because `OperationTarget` deliberately
/// is not ordered; all three parts still distinguish a moved session or a
/// replaced connection from the same raw request ID.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RequestKey {
    Permission {
        session: SessionKey,
        binding: BindingRevision,
        epoch: ConnectionEpoch,
        request: PermissionId,
    },
    Form {
        session: SessionKey,
        binding: BindingRevision,
        epoch: ConnectionEpoch,
        form: FormId,
    },
    LocationForm {
        server: ServerId,
        directory: LocationKey,
        epoch: ConnectionEpoch,
        form: FormId,
    },
}

/// What the server is waiting for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RequestKind {
    Permission,
    Form,
    LocationForm,
}

impl RequestKind {
    /// The word used in the picker and the status row.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Form => "question",
            Self::LocationForm => "location question",
        }
    }
}

/// The published pieces one inbox rebuild reads.
pub(crate) struct InboxSource<'a> {
    pub(crate) sessions: &'a [SessionSummary],
    pub(crate) permissions: &'a [PermissionView],
    pub(crate) forms: &'a [FormView],
    pub(crate) location_forms: &'a [LocationFormView],
}

/// One actionable request with the context a reader needs to identify it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingRequest {
    pub(crate) key: RequestKey,
    pub(crate) kind: RequestKind,
    /// Owning session. Location forms still name the session that asked.
    pub(crate) session: SessionKey,
    /// Owning directory, for a location-owned form.
    pub(crate) directory: Option<String>,
    /// Whether the owning session is a child of another session.
    pub(crate) child: bool,
    /// Form heading or permission action.
    pub(crate) title: String,
    /// A short second line: the requesting session or directory.
    pub(crate) summary: String,
}

/// Controller-owned request presentation state.
#[derive(Debug, Default)]
pub(crate) struct RequestInbox {
    pending: Vec<PendingRequest>,
    permissions: BTreeMap<RequestKey, PermissionView>,
    forms: BTreeMap<RequestKey, FormView>,
    location_forms: BTreeMap<RequestKey, LocationFormView>,
    dismissed: BTreeSet<RequestKey>,
    /// Parent of each known session, for ancestry-aware presentation:
    /// a request owned by a descendant counts for its displayed ancestor.
    parents: BTreeMap<SessionKey, SessionKey>,
    open: Option<RequestKey>,
    editors: BTreeMap<RequestKey, QuestionView>,
    selected_key: Option<RequestKey>,
    /// When this client first saw each pending request.
    seen: BTreeMap<RequestKey, Instant>,
}

impl RequestInbox {
    /// Rebuilds the pending list from one authoritative publication.
    ///
    /// Returns whether the request that was open is no longer actionable. The
    /// caller closes that editor in response; a request that merely moved
    /// position stays open.
    pub(crate) fn sync(&mut self, source: &InboxSource<'_>, selected: Option<&SessionKey>) -> bool {
        // Remember where the selection sat in the displayed tree list, so
        // the rebuilt list can land on the same row by identity rather
        // than reusing a global index against a filtered list.
        let previous_key = self.selected_key.clone();
        // A previous key outside the displayed tree has no tree row to
        // carry over: land on the first row, matching selected_index_for.
        // Reusing its global index clamped into the tree list would paint
        // a different row than the fallback index the picker reads.
        let previous_tree_index = previous_key.as_ref().map(|key| {
            self.pending_for_tree(selected)
                .iter()
                .position(|request| &request.key == key)
                .unwrap_or(0)
        });
        self.pending.clear();
        self.permissions.clear();
        self.forms.clear();
        self.location_forms.clear();
        self.parents.clear();
        for summary in source.sessions {
            if let Some(parent) = &summary.parent {
                self.parents.insert(
                    summary.key.clone(),
                    SessionKey::new(summary.key.server(), parent.clone()),
                );
            }
        }

        let session_summary =
            |key: &SessionKey| source.sessions.iter().find(|item| &item.key == key);

        for permission in source.permissions.iter().filter(|view| !view.stale) {
            let key = permission_key(permission);
            let session = permission.target.session().clone();
            let summary = session_summary(&session);
            self.pending.push(PendingRequest {
                key: key.clone(),
                kind: RequestKind::Permission,
                directory: summary.map(|item| item.location.clone()),
                child: summary.is_some_and(|item| item.parent.is_some()),
                title: permission.request.action.clone(),
                summary: session.to_string(),
                session,
            });
            self.permissions.insert(key, permission.clone());
        }

        for form in source.forms.iter().filter(|view| !view.stale) {
            let key = form_key(form);
            let session = form.target.session().clone();
            let summary = session_summary(&session);
            self.pending.push(PendingRequest {
                key: key.clone(),
                kind: RequestKind::Form,
                directory: summary.map(|item| item.location.clone()),
                child: summary.is_some_and(|item| item.parent.is_some()),
                title: form.form.title.clone(),
                summary: session.to_string(),
                session,
            });
            self.forms.insert(key, form.clone());
        }

        for form in source.location_forms.iter().filter(|view| !view.stale) {
            let key = location_form_key(form);
            let session = SessionKey::new(form.target.server(), form.form.session_id.clone());
            self.pending.push(PendingRequest {
                key: key.clone(),
                kind: RequestKind::LocationForm,
                directory: Some(form.directory.as_str().to_owned()),
                child: false,
                title: form.form.title.clone(),
                summary: form.directory.as_str().to_owned(),
                session,
            });
            self.location_forms.insert(key, form.clone());
        }

        // The foreground session is first, then children and other sessions.
        // Within one owner the previous order is stable by request identity.
        self.pending.sort_by(|left, right| {
            let left_visible = selected.is_some_and(|session| &left.session == session);
            let right_visible = selected.is_some_and(|session| &right.session == session);
            right_visible
                .cmp(&left_visible)
                .then_with(|| left.session.cmp(&right.session))
                .then_with(|| left.key.cmp(&right.key))
        });

        let live: BTreeSet<&RequestKey> = self.pending.iter().map(|request| &request.key).collect();
        self.dismissed.retain(|key| live.contains(key));
        self.seen.retain(|key, _| live.contains(key));
        let now = Instant::now();
        for request in &self.pending {
            self.seen.entry(request.key.clone()).or_insert(now);
        }
        self.editors.retain(|key, _| live.contains(key));
        let tree_rows = self.pending_for_tree(selected);
        self.selected_key = if tree_rows.is_empty() {
            None
        } else if let Some(by_key) = previous_key
            .as_ref()
            .and_then(|key| tree_rows.iter().find(|row| &row.key == key))
            .map(|row| row.key.clone())
        {
            Some(by_key)
        } else {
            let index = previous_tree_index.unwrap_or(0).min(tree_rows.len() - 1);
            Some(tree_rows[index].key.clone())
        };

        if self.open.as_ref().is_some_and(|key| !live.contains(key)) {
            self.open = None;
            return true;
        }
        false
    }

    /// Every actionable request, foreground first.
    #[must_use]
    pub(crate) fn pending(&self) -> &[PendingRequest] {
        &self.pending
    }

    /// Whether `candidate` is `ancestor` itself or one of its descendants,
    /// walking the parent chain recorded at sync time. A cycle in that
    /// chain stops the walk instead of looping.
    fn is_self_or_descendant(&self, candidate: &SessionKey, ancestor: &SessionKey) -> bool {
        let mut current = candidate.clone();
        let mut visited: BTreeSet<SessionKey> = BTreeSet::new();
        loop {
            if &current == ancestor {
                return true;
            }
            if !visited.insert(current.clone()) {
                return false;
            }
            match self.parents.get(&current) {
                Some(parent) => current = parent.clone(),
                None => return false,
            }
        }
    }

    /// The root of `session`'s tree: itself when it has no recorded
    /// parent (a root, or a session the catalog has not shown yet), else
    /// the top of its parent chain. A cycle stops the walk at the
    /// smallest session in the visited set, so every member of one
    /// cycle shares a single canonical root.
    fn tree_root(&self, session: &SessionKey) -> SessionKey {
        let mut current = session.clone();
        let mut visited: BTreeSet<SessionKey> = BTreeSet::new();
        loop {
            if !visited.insert(current.clone()) {
                return visited
                    .iter()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| current.clone());
            }
            match self.parents.get(&current) {
                Some(parent) => current = parent.clone(),
                None => return current,
            }
        }
    }

    /// Whether both sessions belong to the same tree: the root session
    /// or any of its descendants, whichever thread is displayed.
    fn same_tree(&self, left: &SessionKey, right: &SessionKey) -> bool {
        self.tree_root(left) == self.tree_root(right)
    }

    /// Whether any request waits anywhere in `session`'s tree: the tree
    /// root, the displayed session's siblings, or any descendant.
    /// `None` means the overview, where any request counts. Requests
    /// from other trees never count; a request whose owning session the
    /// catalog has not shown yet is its own root, so it counts only for
    /// itself until its tree is known.
    #[must_use]
    pub(crate) fn needs_input(&self, session: Option<&SessionKey>) -> bool {
        match session {
            Some(session) => self
                .pending
                .iter()
                .any(|request| self.same_tree(&request.session, session)),
            None => !self.pending.is_empty(),
        }
    }

    /// What the session's tree is waiting for from the reader, in one line:
    /// `Waiting for your approval · shell · 4m`. The age is how long this
    /// client has seen the oldest request wait, shown from the first minute.
    /// `None` when nothing waits.
    #[must_use]
    pub(crate) fn waiting_line(&self, session: &SessionKey, now: Instant) -> Option<String> {
        let rows = self.pending_for_tree(Some(session));
        let first = rows.first()?;
        let approvals = rows
            .iter()
            .filter(|row| row.kind == RequestKind::Permission)
            .count();
        let subject = if rows.iter().all(|row| &row.session != session) {
            "Another agent is waiting"
        } else {
            "Waiting"
        };
        let wanted = match approvals {
            0 => "your answer",
            count if count == rows.len() => "your approval",
            _ => "you",
        };
        let mut line = format!("{subject} for {wanted}");
        if rows.len() > 1 {
            line.push_str(&format!(" · {} requests", rows.len()));
        } else if !first.title.is_empty() {
            line.push_str(&format!(" · {}", first.title));
        }
        let minutes = self.longest_wait(&rows, now).as_secs() / 60;
        match (minutes / 60, minutes % 60) {
            (0, 0) => {}
            (0, minutes) => line.push_str(&format!(" · {minutes}m")),
            (hours, minutes) => line.push_str(&format!(" · {hours}h {minutes}m")),
        }
        Some(line)
    }

    /// Time until the age in [`Self::waiting_line`] next changes.
    #[must_use]
    pub(crate) fn next_age_change(&self, session: &SessionKey, now: Instant) -> Option<Duration> {
        let rows = self.pending_for_tree(Some(session));
        rows.first()?;
        let waited = self.longest_wait(&rows, now);
        let minute = Duration::from_secs(60);
        let into = Duration::from_millis(u64::try_from(waited.as_millis() % 60_000).unwrap_or(0));
        Some(minute - into)
    }

    fn longest_wait(&self, rows: &[&PendingRequest], now: Instant) -> Duration {
        rows.iter()
            .filter_map(|row| self.seen.get(&row.key))
            .map(|seen| now.saturating_duration_since(*seen))
            .max()
            .unwrap_or_default()
    }

    /// Whether any request waits for `session` itself or one of its
    /// descendants. Unlike [`Self::needs_input`] this is subtree-scoped,
    /// for per-session counts such as the children waiting total.
    #[must_use]
    pub(crate) fn needs_input_in_subtree(&self, session: &SessionKey) -> bool {
        self.pending
            .iter()
            .any(|request| self.is_self_or_descendant(&request.session, session))
    }

    /// Pending requests belonging to `session`'s tree, in pending order.
    /// `None` means every pending request, as on the overview. Requests
    /// from other trees are retained in the inbox but not listed here.
    #[must_use]
    pub(crate) fn pending_for_tree(&self, session: Option<&SessionKey>) -> Vec<&PendingRequest> {
        match session {
            Some(session) => self
                .pending
                .iter()
                .filter(|request| self.same_tree(&request.session, session))
                .collect(),
            None => self.pending().iter().collect(),
        }
    }

    /// The selected row in the picker, as a position in the global
    /// pending list. Kept for tests that assert on the global position.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn selected(&self) -> usize {
        self.selected_key
            .as_ref()
            .and_then(|key| self.pending.iter().position(|request| &request.key == key))
            .unwrap_or(0)
    }

    /// The selected row index within the displayed tree list, which is
    /// the list the picker actually paints. `None` means unfiltered.
    #[must_use]
    pub(crate) fn selected_index_for(&self, session: Option<&SessionKey>) -> usize {
        let rows = self.pending_for_tree(session);
        if rows.is_empty() {
            return 0;
        }
        self.selected_key
            .as_ref()
            .and_then(|key| rows.iter().position(|request| &request.key == key))
            .unwrap_or(0)
            .min(rows.len() - 1)
    }

    /// Moves the picker selection one row within the displayed tree list,
    /// wrapping at both ends. `None` selects over every pending request.
    pub(crate) fn move_selection(&mut self, session: Option<&SessionKey>, delta: isize) {
        let rows = self.pending_for_tree(session);
        if rows.is_empty() {
            self.selected_key = None;
            return;
        }
        let count = rows.len();
        let current = self
            .selected_key
            .as_ref()
            .and_then(|key| rows.iter().position(|request| &request.key == key))
            .unwrap_or(0)
            .min(count - 1);
        let current = isize::try_from(current).unwrap_or(isize::MAX);
        let length = isize::try_from(count).unwrap_or(isize::MAX);
        let next = (current + delta).rem_euclid(length);
        let next = usize::try_from(next).unwrap_or(0);
        self.selected_key = Some(rows[next].key.clone());
    }

    /// Selects one exact row of the global list, clamped to the list.
    #[cfg(test)]
    pub(crate) fn select(&mut self, index: usize) {
        let clamped = index.min(self.pending.len().saturating_sub(1));
        self.selected_key = self.pending.get(clamped).map(|request| request.key.clone());
    }

    /// The row currently selected in the picker, within the displayed
    /// tree list. `None` selects over every pending request.
    #[must_use]
    pub(crate) fn selected_request(&self, session: Option<&SessionKey>) -> Option<&PendingRequest> {
        let rows = self.pending_for_tree(session);
        let index = self.selected_index_for(session);
        rows.get(index).copied()
    }

    /// The first request anywhere in `session`'s tree that the reader has
    /// not dismissed. Used to present the first arrival without reopening
    /// a request the reader deliberately put away. Requests from other
    /// trees never present.
    #[must_use]
    pub(crate) fn first_visible_for(&self, session: &SessionKey) -> Option<&PendingRequest> {
        self.pending.iter().find(|request| {
            self.same_tree(&request.session, session) && !self.dismissed.contains(&request.key)
        })
    }

    /// Whether this request is currently dismissed.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_dismissed(&self, key: &RequestKey) -> bool {
        self.dismissed.contains(key)
    }

    /// The open request, if the reader has one in front of them.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn open(&self) -> Option<&RequestKey> {
        self.open.as_ref()
    }

    /// Marks one request open and clears its presentation dismissal.
    pub(crate) fn open_key(&mut self, key: &RequestKey) {
        self.dismissed.remove(key);
        self.open = Some(key.clone());
        if self.pending.iter().any(|request| &request.key == key) {
            self.selected_key = Some(key.clone());
        }
    }

    /// Clears the open request without dismissing it.
    pub(crate) fn close(&mut self) {
        self.open = None;
    }

    /// Keeps the editor for a dismissed question and marks it dismissed.
    pub(crate) fn stash_question(&mut self, key: RequestKey, question: QuestionView) {
        self.editors.insert(key.clone(), question);
        self.dismissed.insert(key);
        self.open = None;
    }

    /// Marks a request dismissed without retaining an editor.
    pub(crate) fn dismiss_key(&mut self, key: RequestKey) {
        self.dismissed.insert(key);
        self.open = None;
    }

    /// Takes the retained editor for a question, if the reader dismissed it.
    ///
    /// Returning the editor also clears the presentation dismissal: the
    /// request is in front of the reader again.
    #[must_use]
    pub(crate) fn take_question(&mut self, key: &RequestKey) -> Option<QuestionView> {
        self.dismissed.remove(key);
        self.editors.remove(key)
    }

    /// The captured session permission for one row.
    #[must_use]
    pub(crate) fn permission(&self, key: &RequestKey) -> Option<&PermissionView> {
        self.permissions.get(key)
    }

    /// The captured session form for one row.
    #[must_use]
    pub(crate) fn form(&self, key: &RequestKey) -> Option<&FormView> {
        self.forms.get(key)
    }

    /// The captured location form for one row.
    #[must_use]
    pub(crate) fn location_form(&self, key: &RequestKey) -> Option<&LocationFormView> {
        self.location_forms.get(key)
    }
}

/// Presentation key for a session permission.
#[must_use]
pub(crate) fn permission_key(view: &PermissionView) -> RequestKey {
    RequestKey::Permission {
        session: view.target.session().clone(),
        binding: view.target.expected_binding(),
        epoch: view.target.expected_connection(),
        request: view.request.id.clone(),
    }
}

/// Presentation key for a session form.
#[must_use]
pub(crate) fn form_key(view: &FormView) -> RequestKey {
    RequestKey::Form {
        session: view.target.session().clone(),
        binding: view.target.expected_binding(),
        epoch: view.target.expected_connection(),
        form: view.form.id.clone(),
    }
}

/// Presentation key for a location-owned form.
#[must_use]
pub(crate) fn location_form_key(view: &LocationFormView) -> RequestKey {
    RequestKey::LocationForm {
        server: view.target.server(),
        directory: view.directory.clone(),
        epoch: view.target.expected_connection(),
        form: view.form.id.clone(),
    }
}

/// Presentation key for the editor that is open.
#[must_use]
pub(crate) fn question_key(view: &QuestionView) -> RequestKey {
    if let Some(form) = view.session_view() {
        return form_key(form);
    }
    match view.location_view() {
        Some(form) => location_form_key(form),
        None => unreachable!("a question always holds one captured form"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use harness_api::FormField;
    use harness_api::FormInfo;
    use harness_api::PermissionReply;
    use harness_api::PermissionRequest;
    use identity::BindingRevision;
    use identity::ConnectionEpoch;
    use identity::FormId;
    use identity::LocationKey;
    use identity::LocationTarget;
    use identity::PermissionId;
    use identity::ProjectId;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use runtime::FormView;
    use runtime::LocationFormView;
    use runtime::PermissionView;
    use runtime::SessionActivity;
    use runtime::SessionSummary;

    use super::form_key;
    use super::location_form_key;
    use super::permission_key;
    use super::InboxSource;
    use super::RequestInbox;
    use super::RequestKind;
    use crate::question::QuestionView;

    fn session(server: ServerId, id: &str) -> SessionKey {
        SessionKey::new(server, SessionId::try_new(id).expect("session id"))
    }

    fn target(session: &SessionKey) -> identity::OperationTarget {
        identity::OperationTarget::new(
            session.clone(),
            BindingRevision::new(1),
            ConnectionEpoch::new(1),
        )
    }

    fn form(server: ServerId, session_id: &str, id: &str, title: &str) -> FormView {
        let key = session(server, session_id);
        FormView {
            form: FormInfo {
                id: FormId::try_new(id).expect("form id"),
                session_id: key.session().clone(),
                title: title.to_owned(),
                fields: vec![FormField {
                    key: "answer".to_owned(),
                    kind: "string".to_owned(),
                    title: Some("Answer".to_owned()),
                    description: None,
                    required: true,
                    hidden: false,
                    options: Vec::new(),
                    multiline: false,
                    when: Vec::new(),
                    default: None,
                    custom: false,
                    url: None,
                }],
            },
            target: target(&key),
            stale: false,
        }
    }

    fn permission(server: ServerId, session_id: &str, id: &str) -> PermissionView {
        let key = session(server, session_id);
        PermissionView {
            request: PermissionRequest {
                id: PermissionId::try_new(id).expect("permission id"),
                session_id: key.session().clone(),
                action: "Run a command".to_owned(),
                resources: vec!["cargo test".to_owned()],
                save: Vec::new(),
                message: None,
                decisions: vec![PermissionReply::Once, PermissionReply::Reject],
                remember_scope: None,
            },
            target: target(&key),
            stale: false,
        }
    }

    fn summary(key: &SessionKey, parent: Option<SessionId>) -> SessionSummary {
        SessionSummary {
            permission_mode: None,
            permission_policy: None,
            revert: None,
            key: key.clone(),
            title: key.session().to_string(),
            project_id: ProjectId::try_new("project").expect("project"),
            location: "/work".to_owned(),
            parent,
            updated_ms: 1,
            agent: None,
            pending_agent: None,
            pending_model: None,
            model: None,
            cost: None,
            tokens: harness_api::Usage::default(),
            outcome: None,
            viewed: false,
            idle_ms: None,
            activity: SessionActivity::Idle,
            last_execution: None,
            status_observed_ms: 0,
            busy: false,
            busy_ms: None,
            archived: false,
            binding: BindingRevision::INITIAL,
        }
    }

    fn source<'a>(
        sessions: &'a [SessionSummary],
        forms: &'a [FormView],
        permissions: &'a [PermissionView],
        location_forms: &'a [LocationFormView],
    ) -> InboxSource<'a> {
        InboxSource {
            sessions,
            permissions,
            forms,
            location_forms,
        }
    }

    #[test]
    fn the_waiting_line_says_what_who_and_how_long() {
        let server = ServerId::new();
        let parent = session(server, "ses_parent");
        let child = session(server, "ses_child");
        let sessions = [
            summary(&parent, None),
            summary(&child, Some(parent.session().clone())),
        ];
        let own = [permission(server, "ses_parent", "per_1")];
        let action = own[0].request.action.clone();
        let asks = [form(server, "ses_child", "form_1", "Which one?")];
        let mut inbox = RequestInbox::default();
        let line = |inbox: &RequestInbox, minutes: u64| {
            let later = Instant::now() + Duration::from_secs(minutes * 60 + 1);
            inbox.waiting_line(&parent, later)
        };
        assert_eq!(line(&inbox, 0), None);

        inbox.sync(&source(&sessions, &[], &own, &[]), Some(&parent));
        let approval = format!("Waiting for your approval · {action}");
        assert_eq!(line(&inbox, 0), Some(approval.clone()));
        assert_eq!(line(&inbox, 4), Some(format!("{approval} · 4m")));
        assert_eq!(line(&inbox, 64), Some(format!("{approval} · 1h 4m")));

        // A dismissed request still waits, and still says so.
        let key = inbox.pending()[0].key.clone();
        inbox.dismiss_key(key);
        assert_eq!(line(&inbox, 0), Some(approval));

        inbox.sync(&source(&sessions, &asks, &own, &[]), Some(&parent));
        let both = "Waiting for you · 2 requests";
        assert_eq!(line(&inbox, 0).as_deref(), Some(both));

        inbox.sync(&source(&sessions, &asks, &[], &[]), Some(&parent));
        let asked = "Another agent is waiting for your answer · Which one?";
        assert_eq!(line(&inbox, 0).as_deref(), Some(asked));
        let wait = inbox.next_age_change(&parent, Instant::now());
        assert!(wait.is_some_and(|wait| wait <= Duration::from_secs(60)));
    }

    #[test]
    fn selection_follows_identity_when_an_earlier_request_arrives() {
        let server = ServerId::new();
        let a = session(server, "ses_a");
        let b = session(server, "ses_b");
        let sessions = [summary(&a, None), summary(&b, None)];
        let b_form = form(server, "ses_b", "form_b", "B question");
        let a_form = form(server, "ses_a", "form_a", "A question");
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &[], &[], &[]), None);
        inbox.sync(
            &source(&sessions, std::slice::from_ref(&b_form), &[], &[]),
            None,
        );
        assert_eq!(inbox.selected_key.as_ref(), Some(&form_key(&b_form)));
        inbox.sync(
            &source(&sessions, &[a_form, b_form.clone()], &[], &[]),
            None,
        );
        assert_eq!(
            inbox.selected_key.as_ref(),
            Some(&form_key(&b_form)),
            "an earlier-sorting arrival must not steal the selection"
        );
    }

    #[test]
    fn a_three_node_parent_cycle_shares_one_canonical_root() {
        let server = ServerId::new();
        let a = session(server, "ses_a");
        let b = session(server, "ses_b");
        let c = session(server, "ses_c");
        // A -> B -> C -> A: no member is its own root under the old
        // revisit rule, so same_tree(A, B) was false inside one cycle.
        let sessions = [
            summary(&a, Some(b.session().clone())),
            summary(&b, Some(c.session().clone())),
            summary(&c, Some(a.session().clone())),
        ];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &[], &[], &[]), Some(&a));
        assert_eq!(inbox.tree_root(&a), a);
        assert_eq!(inbox.tree_root(&b), a);
        assert_eq!(inbox.tree_root(&c), a);
        assert!(inbox.same_tree(&a, &b));
        assert!(inbox.same_tree(&b, &c));
        assert!(inbox.same_tree(&a, &c));
    }

    #[test]
    fn pending_lists_inactive_child_and_location_requests() {
        let server = ServerId::new();
        let foreground = session(server, "ses_foreground");
        let child = session(server, "ses_child");
        let inactive = session(server, "ses_inactive");
        let sessions = [
            summary(&foreground, None),
            summary(&child, Some(foreground.session().clone())),
            summary(&inactive, None),
        ];
        let forms = [
            form(server, "ses_inactive", "form_1", "Inactive question"),
            form(server, "ses_child", "form_2", "Child question"),
        ];
        let permissions = [permission(server, "ses_inactive", "perm_1")];
        let location_forms = [LocationFormView {
            form: form(server, "ses_child", "form_3", "Location question").form,
            directory: LocationKey::try_new("/work/project").expect("directory"),
            target: LocationTarget::new(
                server,
                LocationKey::try_new("/work/project").expect("directory"),
                ConnectionEpoch::INITIAL,
            ),
            stale: false,
        }];
        let mut inbox = RequestInbox::default();
        assert!(!inbox.sync(
            &source(&sessions, &forms, &permissions, &location_forms),
            Some(&foreground)
        ));
        assert_eq!(inbox.pending().len(), 4);
        assert!(inbox
            .pending()
            .iter()
            .any(|request| request.kind == RequestKind::LocationForm));
        assert!(inbox.pending().iter().any(|request| request.child));
        assert!(inbox
            .pending()
            .iter()
            .any(|request| request.session == inactive));
    }

    #[test]
    fn any_thread_in_a_tree_surfaces_the_whole_trees_requests() {
        let server = ServerId::new();
        let parent = session(server, "ses_parent");
        let child = session(server, "ses_child");
        let sibling = session(server, "ses_sibling");
        let grandchild = session(server, "ses_grandchild");
        let unrelated = session(server, "ses_unrelated");
        let sessions = [
            summary(&parent, None),
            summary(&child, Some(parent.session().clone())),
            summary(&sibling, Some(parent.session().clone())),
            summary(&grandchild, Some(child.session().clone())),
            summary(&unrelated, None),
        ];
        // One prompt per thread in the tree, plus a foreign tree's prompt.
        let forms = [
            form(server, "ses_parent", "form_parent", "Parent"),
            form(server, "ses_sibling", "form_sibling", "Sibling"),
            form(server, "ses_grandchild", "form_grandchild", "Grandchild"),
            form(server, "ses_unrelated", "form_unrelated", "Unrelated"),
        ];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&child));

        // From every thread in the tree the whole tree needs input; the
        // foreign tree does not count, and vice versa.
        for viewer in [&parent, &child, &sibling, &grandchild] {
            assert!(inbox.needs_input(Some(viewer)), "{viewer} sees the tree");
            let presented = inbox
                .first_visible_for(viewer)
                .expect("a tree request presents from every thread");
            assert_ne!(presented.session, unrelated);
        }
        assert!(inbox.first_visible_for(&unrelated).is_some());
        assert_eq!(
            inbox
                .first_visible_for(&unrelated)
                .expect("own prompt")
                .session,
            unrelated
        );

        // The tree list holds exactly the tree's three prompts, from any
        // thread, and the subtree count stays scoped to one branch.
        let tree_sessions: Vec<SessionKey> = inbox
            .pending_for_tree(Some(&sibling))
            .iter()
            .map(|request| request.session.clone())
            .collect();
        assert_eq!(tree_sessions.len(), 3);
        assert!(!tree_sessions.contains(&unrelated));
        assert_eq!(inbox.pending_for_tree(None).len(), 4);
        assert!(inbox.needs_input_in_subtree(&child));
        // The subtree count is branch-scoped, unlike the tree-wide rule:
        // with only the sibling's prompt live, the child's branch is quiet
        // even though the child's tree still needs input.
        let sibling_only = [form(server, "ses_sibling", "form_sibling", "Sibling")];
        let mut scoped = RequestInbox::default();
        scoped.sync(&source(&sessions, &sibling_only, &[], &[]), Some(&child));
        assert!(scoped.needs_input(Some(&child)));
        assert!(!scoped.needs_input_in_subtree(&child));
        assert!(scoped.needs_input_in_subtree(&sibling));

        // Selection stays inside the tree list: wrapping from its last
        // row lands on its first, never on the foreign prompt.
        inbox.select(2);
        inbox.move_selection(Some(&child), 1);
        assert_eq!(inbox.selected(), 0);
        let selected = inbox
            .selected_request(Some(&child))
            .expect("a tree row is selected");
        assert_ne!(selected.session, unrelated);
    }

    #[test]
    fn selection_follows_the_opened_request_by_identity_not_global_index() {
        let server = ServerId::new();
        let root = session(server, "ses_b");
        let viewer = session(server, "ses_d");
        let sibling = session(server, "ses_e");
        let foreign = session(server, "ses_a");
        let sessions = [
            summary(&root, None),
            summary(&viewer, Some(root.session().clone())),
            summary(&sibling, Some(root.session().clone())),
            summary(&foreign, None),
        ];
        let root_form = form(server, "ses_b", "form_root", "Root");
        let forms = [
            form(server, "ses_d", "form_viewer", "Viewer"),
            form(server, "ses_a", "form_foreign", "Foreign"),
            root_form.clone(),
            form(server, "ses_e", "form_sibling", "Sibling"),
        ];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&viewer));
        // The foreign request sits before the root request in the global
        // list, so a global index for the root row is not its tree index.
        inbox.open_key(&form_key(&root_form));
        assert_eq!(inbox.selected_index_for(Some(&viewer)), 1);
        let selected = inbox
            .selected_request(Some(&viewer))
            .expect("a tree row is selected");
        assert_eq!(selected.key, form_key(&root_form));
        // A resync keeps the same identity selected.
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&viewer));
        assert_eq!(
            inbox
                .selected_request(Some(&viewer))
                .expect("a tree row is selected")
                .key,
            form_key(&root_form)
        );
    }
    #[test]
    fn a_selection_outside_the_displayed_tree_lands_on_its_first_row() {
        let server = ServerId::new();
        let root = session(server, "ses_m");
        let child = session(server, "ses_n");
        let foreign = session(server, "ses_a");
        let sessions = [
            summary(&root, None),
            summary(&child, Some(root.session().clone())),
            summary(&foreign, None),
        ];
        let root_form = form(server, "ses_m", "form_root", "Root");
        let forms = [
            root_form.clone(),
            form(server, "ses_n", "form_child", "Child"),
            form(server, "ses_a", "form_f1", "Foreign one"),
            form(server, "ses_a", "form_f2", "Foreign two"),
        ];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&root));
        // Global row 2 is a foreign request, outside the displayed tree.
        inbox.select(2);
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&root));
        assert_eq!(inbox.selected_index_for(Some(&root)), 0);
        assert_eq!(
            inbox
                .selected_request(Some(&root))
                .expect("a tree row is selected")
                .key,
            form_key(&root_form),
            "the global index of a foreign row must not clamp into the tree"
        );
    }

    #[test]
    fn unseen_session_request_is_retained_until_its_tree_is_known() {
        let server = ServerId::new();
        let parent = session(server, "ses_parent");
        let child = session(server, "ses_child");
        let view = form(server, "ses_child", "form_1", "Choose");
        let forms = [view];
        let mut inbox = RequestInbox::default();

        // The catalog has not shown the child yet: the request is
        // retained in the inbox, but no known tree claims it.
        let sessions = [summary(&parent, None)];
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&parent));
        assert_eq!(inbox.pending().len(), 1, "the request is not lost");
        assert!(inbox.needs_input(None), "the overview still counts it");
        assert!(!inbox.needs_input(Some(&parent)));
        assert!(inbox.first_visible_for(&parent).is_none());
        assert!(inbox.needs_input(Some(&child)), "it counts for its owner");

        // Once the snapshot shows the child under the parent, the same
        // retained request surfaces for the whole tree.
        let sessions = [
            summary(&parent, None),
            summary(&child, Some(parent.session().clone())),
        ];
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&parent));
        assert_eq!(inbox.pending().len(), 1);
        assert!(inbox.needs_input(Some(&parent)));
        assert!(inbox.first_visible_for(&parent).is_some());
    }

    #[test]
    fn dismissal_is_presentation_only_and_keeps_safe_edits() {
        let server = ServerId::new();
        let foreground = session(server, "ses_foreground");
        let view = form(server, "ses_foreground", "form_1", "Choose");
        let sessions = [summary(&foreground, None)];
        let forms = [view.clone()];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&foreground));
        let key = form_key(&view);
        let mut question = QuestionView::new(view.clone());
        question.insert_text("kept");
        inbox.stash_question(key.clone(), question);

        assert!(inbox.is_dismissed(&key));
        assert!(inbox.first_visible_for(&foreground).is_none());
        let reopened = inbox.take_question(&key).expect("retained editor");
        assert_eq!(reopened.form().title, "Choose");
        assert!(!inbox.is_dismissed(&key));
    }

    #[test]
    fn a_replaced_request_starts_visible_again() {
        let server = ServerId::new();
        let foreground = session(server, "ses_foreground");
        let first = form(server, "ses_foreground", "form_1", "First");
        let sessions = [summary(&foreground, None)];
        let forms = [first.clone()];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&foreground));
        inbox.stash_question(form_key(&first), QuestionView::new(first));

        // The same raw form ID on a newer binding is a new instance.
        let mut replaced = form(server, "ses_foreground", "form_1", "Replaced");
        replaced.target = identity::OperationTarget::new(
            foreground.clone(),
            BindingRevision::new(2),
            ConnectionEpoch::new(2),
        );
        let forms = [replaced.clone()];
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&foreground));
        assert!(!inbox.is_dismissed(&form_key(&replaced)));
        assert!(inbox.first_visible_for(&foreground).is_some());
    }

    #[test]
    fn resolution_closes_only_the_matching_open_request() {
        let server = ServerId::new();
        let foreground = session(server, "ses_foreground");
        let first = form(server, "ses_foreground", "form_1", "First");
        let second = permission(server, "ses_foreground", "perm_1");
        let sessions = [summary(&foreground, None)];
        let both_forms = [first.clone()];
        let both_permissions = [second];
        let mut inbox = RequestInbox::default();
        inbox.sync(
            &source(&sessions, &both_forms, &both_permissions, &[]),
            Some(&foreground),
        );
        inbox.open_key(&form_key(&first));
        assert!(!inbox.sync(
            &source(&sessions, &both_forms, &both_permissions, &[]),
            Some(&foreground)
        ));

        // Answering the permission leaves the question open.
        assert!(!inbox.sync(&source(&sessions, &both_forms, &[], &[]), Some(&foreground)));
        assert_eq!(inbox.open(), Some(&form_key(&first)));

        // Resolving the question closes it.
        assert!(inbox.sync(&source(&sessions, &[], &[], &[]), Some(&foreground)));
        assert!(inbox.open().is_none());
    }

    #[test]
    fn navigation_wraps_and_identity_includes_the_server() {
        let first = ServerId::new();
        let second = ServerId::new();
        let one = session(first, "ses_same");
        let two = session(second, "ses_same");
        let sessions = [summary(&one, None)];
        let forms = [
            form(first, "ses_same", "form_1", "One"),
            form(second, "ses_same", "form_1", "Two"),
        ];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &forms, &[], &[]), Some(&one));
        assert_eq!(inbox.pending().len(), 2);
        assert_ne!(inbox.pending()[0].key, inbox.pending()[1].key);
        inbox.select(0);
        inbox.move_selection(None, -1);
        assert_eq!(inbox.selected(), 1);
        inbox.move_selection(None, 1);
        assert_eq!(inbox.selected(), 0);
        drop(two);
    }

    #[test]
    fn location_forms_keep_their_own_target_and_directory() {
        let server = ServerId::new();
        let owner = session(server, "ses_child");
        let sessions = [summary(&owner, None)];
        let location = LocationFormView {
            form: form(server, "ses_child", "form_9", "Location").form,
            directory: LocationKey::try_new("/work/other").expect("directory"),
            target: LocationTarget::new(
                server,
                LocationKey::try_new("/work/other").expect("directory"),
                ConnectionEpoch::INITIAL,
            ),
            stale: false,
        };
        let locations = [location.clone()];
        let mut inbox = RequestInbox::default();
        inbox.sync(&source(&sessions, &[], &[], &locations), Some(&owner));
        let key = location_form_key(&location);
        assert_eq!(inbox.pending()[0].key, key);
        assert_eq!(inbox.pending()[0].directory.as_deref(), Some("/work/other"));
        assert!(inbox.location_form(&key).is_some());
        assert!(inbox.permission(&key).is_none());
        assert_eq!(inbox.pending()[0].kind, RequestKind::LocationForm);

        // A stale instance is not offered.
        let mut stale = location;
        stale.stale = true;
        let locations = [stale];
        inbox.sync(&source(&sessions, &[], &[], &locations), Some(&owner));
        assert!(inbox.pending().is_empty());
    }

    #[test]
    fn permission_key_is_qualified_by_its_connection_target() {
        let server = ServerId::new();
        let key = session(server, "ses_1");
        let first = permission(server, "ses_1", "perm_same");
        let mut second = first.clone();
        second.target =
            identity::OperationTarget::new(key, BindingRevision::new(3), ConnectionEpoch::new(4));
        assert_ne!(permission_key(&first), permission_key(&second));
    }
}
