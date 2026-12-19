//! Session-scoped task list and bounded shell-tail view.

use identity::SessionKey;
use runtime::JobInfo;
use runtime::JobsState;
use runtime::ShellOutputView;

const MAX_JOBS: usize = 128;
const MAX_SHELLS: usize = 32;
const MAX_TAIL_BYTES: usize = 8 * 1024;
const MAX_TAIL_LINES: usize = 80;

/// Only a running subagent with a qualified child can be stopped this way;
/// shells are killed through `remove_shell` instead.
pub(super) fn can_stop_child(job: &JobInfo) -> bool {
    job.status == "running" && job.kind == "subagent" && job.child_session_id.is_some()
}

/// A running shell the server can kill (`DELETE /api/shell/{id}`).
pub(super) fn can_kill_shell(job: &JobInfo) -> bool {
    job.status == "running" && job.kind == "shell" && job.shell_id.is_some()
}

/// Elapsed label from `busy_ms` against the server clock (C3-04/C2-07 rule).
/// `None` when busy is unknown — never invents a duration.
#[must_use]
pub(crate) fn elapsed_label(busy_ms: Option<f64>, server_now_ms: i64) -> Option<String> {
    let busy = busy_ms?;
    if !busy.is_finite() || server_now_ms <= 0 {
        return None;
    }
    let elapsed = ((server_now_ms as f64) - busy).max(0.0);
    Some(margarita_ui::throbber::format_elapsed(elapsed as u128))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Freshness {
    #[default]
    Unavailable,
    Unsupported,
    Confirmed,
    Stale,
}

/// A bounded task view for one exact qualified session.
#[derive(Clone, Debug, Default)]
pub(crate) struct JobsView {
    session: Option<SessionKey>,
    jobs: Vec<JobInfo>,
    total_jobs: usize,
    freshness: Freshness,
    selected: usize,
    selected_id: Option<String>,
    shell_outputs: Vec<ShellOutputView>,
    /// Detail mode open for the selected job (C3-07).
    detail_open: bool,
    output_offset: usize,
    output_height: usize,
    /// The server's authoritative shell list for this location, when read.
    inventory: Option<Result<Vec<harness_api::ShellRecord>, String>>,
    /// One shell's authoritative record, keyed by server shell id.
    shell_records: std::collections::BTreeMap<String, Result<harness_api::ShellRecord, String>>,
}

impl JobsView {
    /// Creates an empty task view.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Applies the latest job and shell-tail facts for one qualified session.
    pub(crate) fn update(
        &mut self,
        session: &SessionKey,
        jobs: &JobsState,
        shell_outputs: &[ShellOutputView],
    ) {
        let session_changed = self.session.as_ref() != Some(session);
        if session_changed {
            self.selected = 0;
            self.selected_id = None;
            self.output_offset = 0;
            self.inventory = None;
            self.shell_records.clear();
        }
        self.session = Some(session.clone());

        // A held id belongs to the old session after a switch; carrying it
        // into the new list would select a same-id job there by accident.
        let prior_id = if session_changed {
            None
        } else {
            self.selected_job().map(|job| job.id.clone())
        };
        let prior_index = self.selected;
        self.freshness = match jobs {
            JobsState::Unavailable => Freshness::Unavailable,
            JobsState::Unsupported => Freshness::Unsupported,
            JobsState::Confirmed(_) => Freshness::Confirmed,
            JobsState::Stale(_) => Freshness::Stale,
            _ => Freshness::Unavailable,
        };
        let records: &[JobInfo] = match jobs {
            JobsState::Confirmed(records) | JobsState::Stale(records) => records.as_slice(),
            JobsState::Unavailable | JobsState::Unsupported => &[],
            _ => &[],
        };
        self.total_jobs = records.len();
        // C3-07 ordering is the stored order: shells, agents, others; running first.
        // Sort before the cap so a running job is not dropped for being stored late.
        // One ordering (see ordered_jobs) so the tracked selection and
        // the overlay list cannot disagree within a group.
        let mut ordered: Vec<&JobInfo> = records.iter().collect();
        ordered.sort_by(|a, b| compare_jobs(a, b));
        self.jobs = ordered.into_iter().take(MAX_JOBS).cloned().collect();

        self.selected = prior_id
            .as_ref()
            .and_then(|id| self.jobs.iter().position(|job| &job.id == id))
            .unwrap_or_else(|| prior_index.min(self.jobs.len().saturating_sub(1)));
        self.selected_id = self.selected_job().map(|job| job.id.clone());

        self.shell_outputs = shell_outputs
            .iter()
            .filter(|output| &output.session == session)
            .take(MAX_SHELLS)
            .map(|output| ShellOutputView {
                tail: bounded_tail(&output.tail),
                ..output.clone()
            })
            .collect();
        self.clamp_output_offset();
    }

    /// Marks every subagent job for `child_session_id` running or finished.
    ///
    /// Used to reconcile a retained parent view against facts learned
    /// while a child is displayed: a child the snapshot no longer
    /// shows working stops offering stop actions, and one working
    /// again becomes stoppable. Selection is re-clamped afterwards.
    pub(crate) fn set_child_running(&mut self, child_session_id: &str, running: bool) {
        for job in &mut self.jobs {
            if job.child_session_id.as_deref() != Some(child_session_id) {
                continue;
            }
            if running {
                job.status = "running".to_owned();
            } else if job.status == "running" {
                // A finished child only leaves "running"; "error" and
                // "cancelled" are terminal states and stay as the server set them.
                job.status = "completed".to_owned();
            }
        }
        self.selected = if self.jobs.is_empty() {
            0
        } else {
            self.selected.min(self.jobs.len() - 1)
        };
        self.selected_id = self.selected_job().map(|job| job.id.clone());
    }

    /// Adds `job` when no held job already names its child session.
    ///
    /// Synthesizes a running subagent row for a sibling the retained
    /// parent view predates. Returns whether the job was added.
    pub(crate) fn ensure_child_job(&mut self, job: JobInfo) -> bool {
        let Some(child) = job.child_session_id.as_deref() else {
            return false;
        };
        if self
            .jobs
            .iter()
            .any(|held| held.child_session_id.as_deref() == Some(child))
        {
            return false;
        }
        // Keep the selected job stable across the insert, matching
        // `update` ordering (shells, agents, others; running first).
        let prior_id = self.selected_job().map(|job| job.id.clone());
        self.jobs.push(job);
        self.jobs.sort_by(compare_jobs);
        // Synthesized rows obey the same cap as server rows, after
        // the sort, so running jobs survive it; the held total
        // counts the synthesized row freshness_label reports on.
        self.total_jobs = self.total_jobs.saturating_add(1);
        self.jobs.truncate(MAX_JOBS);
        self.selected = prior_id
            .as_ref()
            .and_then(|prior| self.jobs.iter().position(|job| &job.id == prior))
            .unwrap_or(0)
            .min(self.jobs.len().saturating_sub(1));
        self.selected_id = self.selected_job().map(|job| job.id.clone());
        true
    }

    /// Applies the location's authoritative shell list. A held shell job the
    /// server now reports as ended stops claiming to run; a failed read keeps
    /// its reason and changes nothing.
    pub(crate) fn apply_inventory(
        &mut self,
        session: &SessionKey,
        result: Result<Vec<harness_api::ShellRecord>, String>,
    ) {
        if self.session.as_ref() != Some(session) {
            return;
        }
        if let Ok(records) = &result {
            for job in &mut self.jobs {
                let Some(shell_id) = job.shell_id.as_deref() else {
                    continue;
                };
                let Some(record) = records.iter().find(|record| record.id == shell_id) else {
                    continue;
                };
                let ended = matches!(
                    record.status,
                    harness_api::ShellStatus::Exited
                        | harness_api::ShellStatus::Timeout
                        | harness_api::ShellStatus::Killed
                );
                if ended && job.status == "running" {
                    job.status = "completed".to_owned();
                }
            }
        }
        self.inventory = Some(result);
    }

    /// Records why the shell list cannot be read, without pretending it is
    /// an empty list.
    pub(crate) fn set_inventory_unavailable(&mut self, reason: String) {
        self.inventory = Some(Err(reason));
    }

    /// Applies one shell's authoritative record.
    pub(crate) fn apply_shell_record(
        &mut self,
        session: &SessionKey,
        shell_id: &str,
        result: Result<harness_api::ShellRecord, String>,
    ) {
        if self.session.as_ref() != Some(session) {
            return;
        }
        self.shell_records.insert(shell_id.to_owned(), result);
    }

    /// The shell list's one-line state, for the overlay subtitle. Empty
    /// before a read, so an unread list is not shown as empty.
    pub(crate) fn inventory_label(&self) -> String {
        match &self.inventory {
            None => String::new(),
            Some(Ok(records)) => format!(" · {} shells", records.len()),
            Some(Err(reason)) => format!(" · shell list unavailable · {reason}"),
        }
    }

    /// One shell's read, when one was made.
    pub(crate) fn shell_record(
        &self,
        shell_id: &str,
    ) -> Option<&Result<harness_api::ShellRecord, String>> {
        self.shell_records.get(shell_id)
    }

    /// Moves focus among the current session's jobs without wrapping.
    pub(crate) fn move_selection(&mut self, delta: i32) {
        if self.jobs.is_empty() {
            return;
        }
        if delta < 0 {
            self.selected = self
                .selected
                .saturating_sub(usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX));
        } else {
            self.selected = self
                .selected
                .saturating_add(usize::try_from(delta).unwrap_or(usize::MAX))
                .min(self.jobs.len().saturating_sub(1));
        }
        self.selected_id = self.selected_job().map(|job| job.id.clone());
        self.output_offset = 0;
    }

    /// Scrolls the selected shell's bounded tail. Positive values move older.
    pub(crate) fn scroll_output(&mut self, delta: i32) {
        if delta < 0 {
            self.output_offset = self
                .output_offset
                .saturating_sub(usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX));
        } else {
            self.output_offset = self
                .output_offset
                .saturating_add(usize::try_from(delta).unwrap_or(usize::MAX));
        }
        self.clamp_output_offset();
    }

    /// Stable upstream identifier for the focused job, if one is selected.
    #[must_use]
    #[cfg(test)]
    fn selected_job_id(&self) -> Option<&str> {
        self.selected_id.as_deref()
    }

    /// Upstream child session of the selected subagent, when present.
    #[must_use]
    pub(crate) fn selected_child(&self) -> Option<&str> {
        self.selected_job()
            .and_then(|job| job.child_session_id.as_deref())
    }

    /// All jobs currently held (for the overlay slot, C1-06).
    pub(crate) fn jobs(&self) -> &[JobInfo] {
        &self.jobs
    }

    /// Index of the selected job (for overlay scrolling, C1-06).
    #[must_use]
    pub(crate) fn selected_index(&self) -> usize {
        self.selected
    }

    /// Whether the detail pane is open (C3-07).
    pub(crate) fn detail_open(&self) -> bool {
        self.detail_open
    }

    /// Opens/closes the detail pane (C3-07 keys).
    pub(crate) fn set_detail_open(&mut self, open: bool) {
        self.detail_open = open;
        self.output_offset = 0;
    }

    /// Shell output tail for one shell id.
    pub(crate) fn shell_tail(&self, shell_id: &str) -> Option<&ShellOutputView> {
        self.shell_outputs.iter().find(|o| o.shell_id == shell_id)
    }

    /// Output scroll offset (PgUp/PgDn in detail).
    pub(crate) fn output_offset(&self) -> usize {
        self.output_offset
    }

    /// Title for one job id.
    pub(crate) fn title_of(&self, job: &JobInfo) -> String {
        job_title(job)
    }

    pub(super) fn selected_job(&self) -> Option<&JobInfo> {
        self.jobs.get(self.selected)
    }

    /// The running shells and subagents, as the inline panel lists them.
    pub(crate) fn running(&self) -> Vec<&JobInfo> {
        self.jobs
            .iter()
            .filter(|job| job.status == "running")
            .collect()
    }

    /// Focuses one job by its server identity, e.g. from the inline panel.
    pub(crate) fn select(&mut self, id: &str) {
        if let Some(index) = self.jobs.iter().position(|job| job.id == id) {
            self.selected = index;
            self.selected_id = Some(id.to_owned());
            self.output_offset = 0;
        }
    }

    pub(crate) fn freshness_label(&self) -> String {
        let omitted = self.total_jobs.saturating_sub(self.jobs.len());
        let suffix = if omitted > 0 {
            format!(" · {} more not shown", omitted)
        } else {
            String::new()
        };
        match self.freshness {
            Freshness::Unavailable => "Task list unavailable or not loaded".to_owned(),
            Freshness::Unsupported => "This server does not provide a task list".to_owned(),
            Freshness::Confirmed if self.total_jobs == 0 => {
                "No background jobs for this session".to_owned()
            }
            Freshness::Confirmed => format!("{} background jobs{suffix}", self.total_jobs),
            Freshness::Stale if self.total_jobs == 0 => {
                "Task list stale · last confirmed empty".to_owned()
            }
            Freshness::Stale => {
                format!(
                    "Task list stale · showing {} last confirmed{suffix}",
                    self.jobs.len()
                )
            }
        }
    }

    fn clamp_output_offset(&mut self) {
        let line_count = self
            .selected_job()
            .and_then(|job| job.shell_id.as_ref())
            .and_then(|shell_id| {
                self.shell_outputs
                    .iter()
                    .find(|output| &output.shell_id == shell_id)
            })
            .map_or(0, |output| output.tail.lines().count());
        self.output_offset = self
            .output_offset
            .min(line_count.saturating_sub(self.output_height));
    }
}

/// Status glyph + colour table (C3-07, spec §11.3).
#[must_use]
pub(crate) fn status_glyph_and_style(status: &str) -> (&'static str, ratatui::style::Style) {
    use ratatui::style::Style;
    match status {
        "running" => (
            "▶",
            Style::default().fg(margarita_ui::theme::BACKGROUND_WORK),
        ),
        "completed" => ("✓", Style::default().fg(margarita_ui::theme::SUCCESS)),
        "error" => ("✗", Style::default().fg(margarita_ui::theme::ERROR)),
        "cancelled" => ("✗", Style::default().fg(margarita_ui::theme::WARNING)),
        _ => ("•", Style::default().fg(margarita_ui::theme::DIM)),
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "shell" => 0,
        "subagent" => 1,
        _ => 2,
    }
}

/// The one job ordering: shells, agents, others; running first;
/// id breaks ties within a group. `update`, `ensure_child_job`, and
/// the overlay all use it, so tracked and rendered order agree.
fn compare_jobs(a: &JobInfo, b: &JobInfo) -> std::cmp::Ordering {
    (kind_rank(&a.kind), a.status != "running", a.id.as_str()).cmp(&(
        kind_rank(&b.kind),
        b.status != "running",
        b.id.as_str(),
    ))
}

/// Ordered jobs for the overlay list: shells, agents, others; running first.
#[must_use]
pub(crate) fn ordered_jobs(jobs: &[JobInfo]) -> Vec<&JobInfo> {
    // The same (kind, running, id) total order JobsView::update
    // applies, so the overlay and the view can never disagree.
    let mut ordered: Vec<&JobInfo> = jobs.iter().collect();
    ordered.sort_by(|a, b| compare_jobs(a, b));
    ordered
}

/// Display kind word for the overlay detail column.
#[must_use]
pub(crate) fn kind_word(kind: &str) -> &'static str {
    match kind {
        "shell" => "shell",
        "subagent" => "agent",
        _ => "task",
    }
}

/// Last `count` lines of a shell tail (sanitized), newest last.
#[must_use]
pub(crate) fn shell_tail_lines(tail: &str, count: usize) -> Vec<String> {
    let lines: Vec<String> = tail
        .lines()
        .map(|line| sanitize(&line.replace('\t', " ")))
        .collect();
    let first = lines.len().saturating_sub(count);
    lines[first..].to_vec()
}

pub(crate) fn job_title(job: &JobInfo) -> String {
    match job.kind.as_str() {
        "shell" => job
            .title
            .clone()
            .or_else(|| job.command.clone())
            .unwrap_or_else(|| "Shell task".to_owned()),
        "subagent" => job
            .title
            .clone()
            .or_else(|| job.description.clone())
            .unwrap_or_else(|| "Subagent task".to_owned()),
        _ => job
            .title
            .clone()
            .unwrap_or_else(|| "Background task".to_owned()),
    }
}

/// The server's own lifecycle word for one shell record.
pub(crate) fn shell_status_word(status: harness_api::ShellStatus) -> &'static str {
    match status {
        harness_api::ShellStatus::Running => "running",
        harness_api::ShellStatus::Exited => "exited",
        harness_api::ShellStatus::Timeout => "timed out",
        harness_api::ShellStatus::Killed => "killed",
        harness_api::ShellStatus::Unknown => "unknown",
    }
}

pub(crate) fn status_label(status: &str) -> &'static str {
    match status {
        "running" => "running",
        "completed" => "completed",
        "error" => "failed",
        "cancelled" => "cancelled",
        _ => "unknown",
    }
}

fn bounded_tail(text: &str) -> String {
    let start = text.len().saturating_sub(MAX_TAIL_BYTES);
    let start = text
        .char_indices()
        .find(|(offset, _)| *offset >= start)
        .map_or(text.len(), |(offset, _)| offset);
    let tail = &text[start..];
    let lines = tail.lines().collect::<Vec<_>>();
    let first = lines.len().saturating_sub(MAX_TAIL_LINES);
    lines[first..].join("\n")
}

fn sanitize(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\n' | '\t' => safe.push(character),
            '\u{1b}' => safe.push('␛'),
            '\u{7f}' => safe.push('␡'),
            character if character.is_control() => {
                safe.push(char::from_u32(0x2400 + u32::from(character)).unwrap_or('�'));
            }
            character if is_bidi_control(character) => {
                safe.push_str(&format!("[U+{:04X}]", u32::from(character)));
            }
            character => safe.push(character),
        }
    }
    safe
}

fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;

    use super::can_stop_child;
    use super::Freshness;
    use super::JobsView;
    use runtime::JobInfo;
    use runtime::JobsState;
    use runtime::ShellOutputView;

    #[test]
    fn elapsed_label_uses_server_clock_and_never_invents() {
        assert_eq!(
            super::elapsed_label(Some(6_000.0), 66_000),
            Some("1m 0s".to_owned())
        );
        assert_eq!(super::elapsed_label(None, 66_000), None);
        assert_eq!(super::elapsed_label(Some(6_000.0), 0), None);
        assert_eq!(
            super::elapsed_label(Some(70_000.0), 66_000),
            Some("0s".to_owned())
        );
    }

    #[test]
    fn only_running_child_jobs_offer_stop() {
        let shell = job("shell");
        assert!(!can_stop_child(&shell));
        // A shell job carrying a child id is still a shell: kind wins.
        let shell_with_child = JobInfo {
            child_session_id: Some("ses_child".to_owned()),
            ..job("shell")
        };
        assert!(!can_stop_child(&shell_with_child));

        let child = JobInfo {
            id: "child".to_owned(),
            kind: "subagent".to_owned(),
            child_session_id: Some("ses_child".to_owned()),
            shell_id: None,
            command: None,
            ..job("child")
        };
        assert!(can_stop_child(&child));
        assert!(!can_stop_child(&JobInfo {
            status: "completed".to_owned(),
            ..child
        }));
    }

    #[test]
    fn a_finished_child_keeps_its_error_or_cancelled_status() {
        let session = session(ServerId::new());
        let child = |id: &str, status: &str| JobInfo {
            kind: "subagent".to_owned(),
            status: status.to_owned(),
            child_session_id: Some(format!("ses_{id}")),
            shell_id: None,
            command: None,
            ..job(id)
        };
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![
                child("failed", "error"),
                child("stopped", "cancelled"),
                child("working", "running"),
            ]),
            &[],
        );

        view.set_child_running("ses_failed", false);
        view.set_child_running("ses_stopped", false);
        view.set_child_running("ses_working", false);

        let status_of = |id: &str| {
            view.jobs
                .iter()
                .find(|job| job.id == id)
                .map(|job| job.status.clone())
        };
        assert_eq!(status_of("failed").as_deref(), Some("error"));
        assert_eq!(status_of("stopped").as_deref(), Some("cancelled"));
        assert_eq!(status_of("working").as_deref(), Some("completed"));
    }

    #[test]
    fn a_running_job_past_the_cap_in_stored_order_is_still_listed() {
        let session = session(ServerId::new());
        let mut records: Vec<JobInfo> = (0..super::MAX_JOBS)
            .map(|index| JobInfo {
                status: "completed".to_owned(),
                ..job(&format!("done-{index}"))
            })
            .collect();
        records.push(job("running-last"));

        let mut view = JobsView::new();
        view.update(&session, &JobsState::Confirmed(records), &[]);

        assert_eq!(
            view.jobs.first().map(|job| job.id.as_str()),
            Some("running-last"),
            "running jobs sort first before the cap is applied"
        );
        assert_eq!(view.jobs.len(), super::MAX_JOBS);
    }

    fn session(server: ServerId) -> SessionKey {
        SessionKey::new(server, SessionId::try_new("ses_same").expect("session id"))
    }

    fn job(id: &str) -> JobInfo {
        JobInfo {
            id: id.to_owned(),
            session_id: None,
            kind: "shell".to_owned(),
            status: "running".to_owned(),
            title: None,
            description: None,
            shell_id: Some("shell-1".to_owned()),
            command: Some("cargo test".to_owned()),
            child_session_id: None,
        }
    }

    #[test]
    fn view_ordering_matches_ordered_jobs() {
        let session = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("job-b"), job("job-a")]),
            &[],
        );
        let view_ids: Vec<&str> = view.jobs.iter().map(|job| job.id.as_str()).collect();
        let ordered_ids: Vec<&str> = super::ordered_jobs(&view.jobs)
            .iter()
            .map(|job| job.id.as_str())
            .collect();
        assert_eq!(view_ids, ordered_ids);
        assert_eq!(
            view_ids,
            ["job-a", "job-b"],
            "the canonical (kind, running, id) order breaks ties by id"
        );
    }

    #[test]
    fn ensure_child_job_without_a_prior_selection_lands_on_the_first_row() {
        let mut view = JobsView::new();
        view.selected = 7;
        let child = JobInfo {
            kind: "subagent".to_owned(),
            child_session_id: Some("ses_child".to_owned()),
            ..job("child-1")
        };
        assert!(view.ensure_child_job(child));
        assert_eq!(view.selected, 0);
        assert_eq!(view.selected_job_id(), Some("child-1"));
    }

    fn shell_output(session: SessionKey, tail: &str) -> ShellOutputView {
        ShellOutputView {
            session,
            shell_id: "shell-1".to_owned(),
            tail: tail.to_owned(),
            cursor: 0,
            size: u64::try_from(tail.len()).unwrap_or(u64::MAX),
            truncated: false,
        }
    }

    #[test]
    fn stale_jobs_are_labeled_and_retain_last_confirmed_rows() {
        let session = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(&session, &JobsState::Stale(vec![job("job-1")]), &[]);

        assert_eq!(view.freshness, Freshness::Stale);
        assert_eq!(view.selected_job_id(), Some("job-1"));
        assert!(view.freshness_label().contains("stale"));
    }

    #[test]
    fn a_session_switch_does_not_carry_the_old_selection_id() {
        let server = ServerId::new();
        let first_session = session(server);
        let second_session =
            SessionKey::new(server, SessionId::try_new("ses_other").expect("session id"));
        let mut view = JobsView::new();
        view.update(
            &first_session,
            &JobsState::Confirmed(vec![job("first"), job("shared-id")]),
            &[],
        );
        view.select("shared-id");
        assert_eq!(view.selected_job_id(), Some("shared-id"));

        view.update(
            &second_session,
            &JobsState::Confirmed(vec![job("other-first"), job("shared-id")]),
            &[],
        );
        assert_eq!(
            view.selected_job_id(),
            Some("other-first"),
            "the same id in the new session is a different job"
        );
        assert_eq!(view.selected_index(), 0);
    }

    #[test]
    fn a_stale_label_reports_the_shown_count_not_the_total() {
        let session = session(ServerId::new());
        let records: Vec<JobInfo> = (0..super::MAX_JOBS + 5)
            .map(|index| job(&format!("job-{index}")))
            .collect();
        let mut view = JobsView::new();
        view.update(&session, &JobsState::Stale(records), &[]);
        let label = view.freshness_label();
        assert!(
            label.contains(&format!("showing {} last confirmed", super::MAX_JOBS)),
            "{label}"
        );
        assert!(label.contains("5 more not shown"), "{label}");
    }

    #[test]
    fn selection_follows_job_identity_when_server_order_changes() {
        let session = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("job-1"), job("job-2")]),
            &[],
        );
        view.move_selection(1);
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("job-2"), job("job-1")]),
            &[],
        );

        assert_eq!(view.selected_job_id(), Some("job-2"));
        // The canonical order is kind, running, then id (the same
        // order the overlay renders), so job-2 stays at index 1
        // whichever order the server sent; selection follows the
        // identity, not the server's row position.
        assert_eq!(view.selected, 1);
    }

    #[test]
    fn status_glyph_table_matches_spec() {
        use ratatui::style::Style;
        assert_eq!(
            super::status_glyph_and_style("running"),
            (
                "▶",
                Style::default().fg(margarita_ui::theme::BACKGROUND_WORK)
            )
        );
        assert_eq!(
            super::status_glyph_and_style("completed"),
            ("✓", Style::default().fg(margarita_ui::theme::SUCCESS))
        );
        assert_eq!(
            super::status_glyph_and_style("error"),
            ("✗", Style::default().fg(margarita_ui::theme::ERROR))
        );
        assert_eq!(
            super::status_glyph_and_style("cancelled"),
            ("✗", Style::default().fg(margarita_ui::theme::WARNING))
        );
        assert_eq!(
            super::status_glyph_and_style("weird"),
            ("•", Style::default().fg(margarita_ui::theme::DIM))
        );
    }

    #[test]
    fn ordered_jobs_orders_by_kind_running_then_id() {
        let mut agent_done = job("a-done");
        agent_done.kind = "subagent".to_owned();
        agent_done.status = "completed".to_owned();
        let mut shell_done = job("s-done");
        shell_done.status = "completed".to_owned();
        let jobs = vec![agent_done, job("a-run"), shell_done, job("s-run")];
        let mut jobs2 = jobs.clone();
        jobs2[1].kind = "subagent".to_owned();
        jobs2[3].kind = "shell".to_owned();
        let ordered: Vec<&str> = super::ordered_jobs(&jobs2)
            .iter()
            .map(|j| j.id.as_str())
            .collect();
        assert_eq!(
            ordered,
            ["s-run", "s-done", "a-run", "a-done"],
            "{ordered:?}"
        );
    }

    #[test]
    fn shell_tail_lines_returns_the_newest_lines() {
        // shell tail last lines
        let tail = (0..20)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shown = super::shell_tail_lines(&tail, 10);
        assert_eq!(shown.len(), 10);
        assert_eq!(shown[0], "line10");
        assert_eq!(shown[9], "line19");
    }

    #[test]
    fn update_order_matches_the_overlay_order_within_a_group() {
        let session = session(ServerId::new());
        let mut view = JobsView::new();
        // Same kind and status: server order is b, a. The overlay
        // (ordered_jobs) breaks the tie by id, so update must too,
        // or Down moves to a row that is not visually next.
        view.update(
            &session,
            &JobsState::Confirmed(vec![job("b-job"), job("a-job")]),
            &[],
        );
        let held: Vec<&str> = view.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(held, ["a-job", "b-job"]);
        let overlay: Vec<&str> = super::ordered_jobs(&view.jobs)
            .iter()
            .map(|j| j.id.as_str())
            .collect();
        assert_eq!(held, overlay);
    }

    #[test]
    fn ensure_child_job_respects_the_cap_and_the_held_total() {
        let session = session(ServerId::new());
        let records: Vec<JobInfo> = (0..super::MAX_JOBS)
            .map(|i| job(&format!("job-{i}")))
            .collect();
        let mut view = JobsView::new();
        view.update(&session, &JobsState::Confirmed(records), &[]);
        let mut child = job("child-1");
        child.kind = "subagent".to_owned();
        child.child_session_id = Some("ses_child".to_owned());
        assert!(view.ensure_child_job(child));
        assert_eq!(view.jobs.len(), super::MAX_JOBS, "the cap still holds");
        assert_eq!(view.total_jobs, super::MAX_JOBS + 1);
        assert!(
            view.freshness_label().contains("1 more not shown"),
            "{}",
            view.freshness_label()
        );
    }

    #[test]
    fn shell_tail_is_scoped_to_the_qualified_session() {
        let owner = session(ServerId::new());
        let other_server = session(ServerId::new());
        let mut view = JobsView::new();
        view.update(
            &owner,
            &JobsState::Confirmed(vec![job("job-1")]),
            &[
                shell_output(other_server, "wrong owner"),
                shell_output(owner.clone(), "right owner"),
            ],
        );

        assert_eq!(view.shell_outputs.len(), 1);
        assert_eq!(view.shell_outputs[0].tail, "right owner");
    }
}

#[cfg(test)]
mod inventory_tests {
    use super::JobsView;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use runtime::JobInfo;
    use runtime::JobsState;

    fn session(id: &str) -> SessionKey {
        SessionKey::new(ServerId::new(), SessionId::try_new(id).expect("session id"))
    }

    fn shell_job(id: &str, shell_id: &str) -> JobInfo {
        JobInfo {
            id: id.to_owned(),
            session_id: None,
            kind: "shell".to_owned(),
            status: "running".to_owned(),
            title: None,
            description: None,
            shell_id: Some(shell_id.to_owned()),
            command: Some("cargo test".to_owned()),
            child_session_id: None,
        }
    }

    fn record(
        shell_id: &str,
        status: harness_api::ShellStatus,
        exit: Option<f64>,
    ) -> harness_api::ShellRecord {
        harness_api::ShellRecord {
            id: shell_id.to_owned(),
            status,
            command: "cargo test".to_owned(),
            cwd: None,
            exit,
        }
    }

    #[test]
    fn an_ended_shell_stops_claiming_to_run_and_a_running_one_stays() {
        let session = session("ses_jobs");
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![shell_job("done", "sh_1"), shell_job("live", "sh_2")]),
            &[],
        );
        view.apply_inventory(
            &session,
            Ok(vec![
                record("sh_1", harness_api::ShellStatus::Exited, Some(0.0)),
                record("sh_2", harness_api::ShellStatus::Running, None),
            ]),
        );
        let status_of = |id: &str| {
            view.jobs
                .iter()
                .find(|job| job.id == id)
                .map(|job| job.status.clone())
        };
        assert_eq!(status_of("done").as_deref(), Some("completed"));
        assert_eq!(status_of("live").as_deref(), Some("running"));
    }

    #[test]
    fn a_failed_list_keeps_its_reason_and_changes_no_job() {
        let session = session("ses_jobs");
        let mut view = JobsView::new();
        view.update(
            &session,
            &JobsState::Confirmed(vec![shell_job("job", "sh_1")]),
            &[],
        );
        view.apply_inventory(&session, Err("offline".to_owned()));
        assert_eq!(view.jobs[0].status, "running");
        let label = view.inventory_label();
        assert!(label.contains("unavailable"), "{label}");
        assert!(label.contains("offline"), "{label}");
    }

    #[test]
    fn an_empty_authoritative_list_is_zero_shells_not_an_error() {
        let session = session("ses_jobs");
        let mut view = JobsView::new();
        view.update(&session, &JobsState::Confirmed(Vec::new()), &[]);
        assert_eq!(view.inventory_label(), "", "an unread list adds nothing");
        view.apply_inventory(&session, Ok(Vec::new()));
        assert_eq!(view.inventory_label(), " · 0 shells");
    }

    #[test]
    fn a_record_from_another_session_is_dropped() {
        let owner = session("ses_owner");
        let other = session("ses_other");
        let mut view = JobsView::new();
        view.update(&owner, &JobsState::Confirmed(Vec::new()), &[]);
        view.apply_shell_record(
            &other,
            "sh_1",
            Ok(record("sh_1", harness_api::ShellStatus::Exited, Some(1.0))),
        );
        assert!(view.shell_record("sh_1").is_none());
        view.apply_shell_record(
            &owner,
            "sh_1",
            Ok(record("sh_1", harness_api::ShellStatus::Exited, Some(1.0))),
        );
        assert!(view.shell_record("sh_1").is_some());
    }

    #[test]
    fn a_session_switch_forgets_the_old_inventory() {
        let first = session("ses_first");
        let second = session("ses_second");
        let mut view = JobsView::new();
        view.update(&first, &JobsState::Confirmed(Vec::new()), &[]);
        view.apply_inventory(&first, Ok(Vec::new()));
        view.update(&second, &JobsState::Confirmed(Vec::new()), &[]);
        assert_eq!(view.inventory_label(), "");
    }
}
