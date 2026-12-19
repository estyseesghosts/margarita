//! Skills from the bottom overlay slot: list, read a file, activate.
//!
//! The runtime publishes each location's skill catalog (identity, name,
//! optional description and the auto-invoke flag) and refreshes it when the
//! server reports `skill.updated`. File bodies and activation go through the
//! attached supervisor's commands, so nothing here keeps a body or a path in
//! catalog state.

use anyhow::Context;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use harness_api::SkillSummary;
use ratatui::text::Line;
use runtime::CatalogStatus;
use runtime::CatalogView;

use super::App;
use crate::app::notice::Notice;
use crate::app::screen::Screen;
use crate::app::shell::effects::Effects;
use crate::app::shell::overlay::LinesContent;
use crate::editor::composer_lines;
use crate::editor::Editor;
use crate::service::ClientService;

/// Most bytes one skill file read may return. The server errors on a larger
/// file instead of truncating it, so this is a budget, not a cut.
pub(crate) const MAX_SKILL_FILE_BYTES: usize = 64 * 1024;

/// The default file read when a skill is opened.
const SKILL_ENTRY: &str = "SKILL.md";

/// The skills overlay's reader state.
pub(crate) struct Skills {
    selection: usize,
    mode: SkillsMode,
    pending: bool,
    feedback: Option<String>,
    /// Extra roots this frontend has set for the location. The runtime has no
    /// read for them, so this is everything the overlay can honestly show.
    extra_roots: Vec<String>,
}

enum SkillsMode {
    List,
    File(SkillFile),
    Path {
        purpose: PathPurpose,
        editor: Box<Editor>,
    },
    Activate(SkillFile),
}

/// What the shared path editor is entering.
#[derive(Clone, Debug)]
enum PathPurpose {
    /// A file under the selected skill.
    File(SkillFile),
    /// One extra root searched for skills.
    Root,
}

/// One skill configuration write, through the neutral catalog contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SkillConfigAction {
    /// Enable or disable one published skill.
    Enable {
        /// Display name for the completion.
        name: String,
        /// The one skill the write selects.
        selector: harness_api::SkillSelector,
        /// The requested state; the server can override it.
        enabled: bool,
    },
    /// Replace the extra roots with an authoritative list.
    ExtraRoots {
        /// The root just added.
        root: String,
        /// The whole list, which the server treats as authoritative.
        roots: Vec<String>,
    },
}

impl SkillConfigAction {
    /// What the completion reports, in the present tense.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Enable { name, enabled, .. } => {
                format!("{} {name}", if *enabled { "Enable" } else { "Disable" })
            }
            Self::ExtraRoots { root, .. } => format!("Add skill root {root}"),
        }
    }
}

/// The one line under the list naming the extra roots this frontend set.
/// Empty when there are none: the runtime reports no roots to invent.
fn extra_roots_line(roots: &[String]) -> Option<String> {
    (!roots.is_empty()).then(|| format!("Extra roots · {}", roots.join(", ")))
}

/// The selector for one published skill: its name, or its server path when
/// the name is empty.
fn skill_selector(skill: &SkillSummary) -> harness_api::SkillSelector {
    if skill.name.is_empty() {
        harness_api::SkillSelector::Path(skill.id.clone())
    } else {
        harness_api::SkillSelector::Name(skill.name.clone())
    }
}

/// One skill file being read or shown.
#[derive(Clone, Debug)]
struct SkillFile {
    skill_id: String,
    name: String,
    path: String,
    state: FileState,
    scroll: usize,
}

/// What the file view currently knows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FileState {
    Loading,
    Loaded(String),
    Failed(String),
    Unavailable(String),
}

impl Skills {
    pub(crate) const fn new() -> Self {
        Self {
            selection: 0,
            mode: SkillsMode::List,
            pending: false,
            feedback: None,
            extra_roots: Vec::new(),
        }
    }

    /// Forgets the selection and any half-finished step. The extra roots this
    /// frontend set stay: the server keeps them and nothing here can re-read
    /// them.
    pub(crate) fn reset(&mut self) {
        let extra_roots = std::mem::take(&mut self.extra_roots);
        *self = Self::new();
        self.extra_roots = extra_roots;
    }

    fn select(&mut self, index: usize, count: usize) {
        self.selection = index.min(count.saturating_sub(1));
    }

    /// Handles Esc. Returns true when the key was consumed: each sub-step
    /// goes back one level and the list closes the overlay onto its base.
    pub(crate) fn escape(&mut self, screen: &mut Screen) -> bool {
        match std::mem::replace(&mut self.mode, SkillsMode::List) {
            SkillsMode::List => screen.close_overlay(),
            SkillsMode::File(_) => self.mode = SkillsMode::List,
            SkillsMode::Path { purpose, .. } => match purpose {
                PathPurpose::File(file) => self.mode = SkillsMode::File(file),
                PathPurpose::Root => self.mode = SkillsMode::List,
            },
            SkillsMode::Activate(file) => self.mode = SkillsMode::File(file),
        }
        true
    }
}

impl Default for Skills {
    fn default() -> Self {
        Self::new()
    }
}

/// Skill rows for the list mode. A missing description is named as absent,
/// never shown as an empty string.
pub(crate) fn skill_rows(skills: &[SkillSummary], selected: usize) -> Vec<Line<'static>> {
    let label_width = skills
        .iter()
        .map(|skill| unicode_width::UnicodeWidthStr::width(skill.name.as_str()))
        .max()
        .unwrap_or(0)
        .max(1);
    skills
        .iter()
        .enumerate()
        .map(|(index, skill)| {
            let mut detail = match &skill.description {
                Some(description) => description.clone(),
                None => "no description".to_owned(),
            };
            if skill.autoinvoke {
                detail.push_str(" · auto");
            }
            margarita_ui::ui::list_row(
                &margarita_ui::ui::Row {
                    label: &skill.name,
                    detail: &detail,
                    selected: index == selected,
                    enabled: true,
                },
                label_width,
                200,
            )
        })
        .collect()
}

/// List-mode body for the catalog's state, named rather than zeroed.
pub(crate) fn catalog_lines(
    unavailable: Option<&str>,
    catalog: Option<&CatalogView<SkillSummary>>,
    selected: usize,
) -> Vec<Line<'static>> {
    if let Some(reason) = unavailable {
        return vec![Line::from(format!(
            "Skills are unavailable on this harness · {reason}"
        ))];
    }
    let Some(catalog) = catalog else {
        return vec![Line::from(
            "Skills have not been read for this location yet.",
        )];
    };
    match &catalog.status {
        CatalogStatus::Unloaded => vec![Line::from(
            "Skills have not been read for this location yet.",
        )],
        CatalogStatus::Loading => vec![Line::from("Reading skills…")],
        CatalogStatus::Failed { message } => {
            vec![Line::from(format!("The skill catalog failed · {message}"))]
        }
        CatalogStatus::Loaded if catalog.items.is_empty() => {
            vec![Line::from("No skills are published for this location.")]
        }
        CatalogStatus::Loaded => skill_rows(&catalog.items, selected),
    }
}

/// File-view body: the bounded read's result, with an empty file named as
/// empty and a failure named as a failure.
pub(crate) fn file_lines(state: &FileState, path: &str) -> Vec<Line<'static>> {
    match state {
        FileState::Loading => vec![Line::from(format!("Reading {path}…"))],
        FileState::Failed(message) => vec![Line::from(format!("Read failed · {message}"))],
        FileState::Unavailable(reason) => {
            vec![Line::from(format!("Unavailable · {reason}"))]
        }
        FileState::Loaded(text) if text.is_empty() => {
            vec![Line::from(format!("{path} is empty."))]
        }
        FileState::Loaded(text) => text
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect(),
    }
}

impl App {
    /// Skills overlay content: the catalog, one skill file, a path editor,
    /// or the resume choice.
    pub(super) fn skills_overlay_lines(&self, width: u16) -> LinesContent {
        let snapshot = self.conversation.snapshot.as_deref();
        let session = self.conversation.session.as_ref();
        let unavailable = snapshot.and_then(|snapshot| {
            snapshot
                .capabilities
                .state(harness_api::Feature::Skills)
                .reason()
        });
        let catalog = session
            .zip(snapshot)
            .and_then(|(session, snapshot)| snapshot.catalog_for(session))
            .map(|catalog| &catalog.skills);
        match &self.skills.mode {
            SkillsMode::List => {
                let mut lines = catalog_lines(unavailable, catalog, self.skills.selection);
                if let Some(line) = extra_roots_line(&self.skills.extra_roots) {
                    lines.push(Line::from(line));
                }
                if let Some(feedback) = &self.skills.feedback {
                    lines.push(Line::from(feedback.clone()));
                }
                let listed = catalog.is_some_and(|catalog| {
                    matches!(catalog.status, CatalogStatus::Loaded) && !catalog.items.is_empty()
                });
                let mut hints = Vec::new();
                if listed {
                    hints.push("↑/↓ to select".to_owned());
                    hints.push("enter to view files".to_owned());
                    hints.push("e to enable/disable".to_owned());
                    hints.push("r to add root".to_owned());
                }
                hints.push("esc to close".to_owned());
                LinesContent {
                    title: "Skills".to_owned(),
                    subtitle: None,
                    hints,
                    lines,
                    scroll: self.skills.selection,
                }
            }
            SkillsMode::File(file) => {
                let mut lines = file_lines(&file.state, &file.path);
                if let Some(feedback) = &self.skills.feedback {
                    lines.push(Line::from(feedback.clone()));
                }
                LinesContent {
                    title: format!("Skill · {}", file.name),
                    subtitle: Some(file.path.clone()),
                    hints: vec![
                        "↑/↓ to scroll".to_owned(),
                        "f to read another file".to_owned(),
                        "a to activate".to_owned(),
                        "esc to go back".to_owned(),
                    ],
                    lines,
                    scroll: file.scroll,
                }
            }
            SkillsMode::Path { purpose, editor } => {
                let body_width = usize::from(width.max(1)).saturating_sub(4).max(1);
                let layout = composer_lines(editor.text(), editor.cursor(), body_width);
                let (title, prompt, hint) = match purpose {
                    PathPurpose::File(_) => (
                        "Read skill file",
                        "Path relative to the skill root.",
                        "enter to read",
                    ),
                    PathPurpose::Root => (
                        "Add skill root",
                        "Directory searched for skills, in the server's path syntax.",
                        "enter to add root",
                    ),
                };
                let mut lines = vec![Line::from(prompt)];
                lines.extend(layout.lines.into_iter().map(Line::from));
                if let Some(feedback) = &self.skills.feedback {
                    lines.push(Line::from(feedback.clone()));
                }
                LinesContent {
                    title: title.to_owned(),
                    subtitle: None,
                    hints: vec![hint.to_owned(), "esc to go back".to_owned()],
                    lines,
                    scroll: 0,
                }
            }
            SkillsMode::Activate(file) => LinesContent {
                title: "Activate skill".to_owned(),
                subtitle: Some(file.name.clone()),
                hints: vec![
                    "enter to activate".to_owned(),
                    "r to activate and resume".to_owned(),
                    "esc to cancel".to_owned(),
                ],
                lines: vec![
                    Line::from(format!("Activate {} in this session?", file.name)),
                    Line::from("enter  activate without resuming the turn"),
                    Line::from("r      activate and resume the turn"),
                ],
                scroll: 0,
            },
        }
    }

    /// Skills overlay keys: list, read, path entry, activation.
    pub(super) async fn skills_key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        key: KeyEvent,
    ) -> Result<()> {
        if key.code == KeyCode::Esc {
            self.skills.escape(&mut self.screen);
            return Ok(());
        }
        if self.skills.pending || key.kind != KeyEventKind::Press {
            return Ok(());
        }
        let Some(session) = self.conversation.session.clone() else {
            return Ok(());
        };
        let Some(snapshot) = self.conversation.snapshot.clone() else {
            return Ok(());
        };
        let Some(summary) = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
        else {
            return Ok(());
        };
        let location = summary.location.clone();
        let mode = std::mem::replace(&mut self.skills.mode, SkillsMode::List);
        match mode {
            SkillsMode::List => {
                let skills = snapshot
                    .catalog_for(&session)
                    .map(|catalog| catalog.skills.items.clone())
                    .unwrap_or_default();
                match key.code {
                    KeyCode::Up => {
                        self.skills
                            .select(self.skills.selection.saturating_sub(1), skills.len());
                    }
                    KeyCode::Down => {
                        let next = self.skills.selection.saturating_add(1);
                        self.skills.select(next, skills.len());
                    }
                    KeyCode::Enter => {
                        let Some(skill) = skills.get(self.skills.selection) else {
                            return Ok(());
                        };
                        let mut file = SkillFile {
                            skill_id: skill.id.clone(),
                            name: skill.name.clone(),
                            path: SKILL_ENTRY.to_owned(),
                            state: FileState::Loading,
                            scroll: 0,
                        };
                        if let Some(reason) =
                            capability_reason(&snapshot, harness_api::Feature::SkillFiles)
                        {
                            file.state = FileState::Unavailable(reason);
                            self.skills.mode = SkillsMode::File(file);
                            return Ok(());
                        }
                        let read = SkillRead::of(&file);
                        self.skills.mode = SkillsMode::File(file);
                        dispatch_skill_read(service, effects, &session, &location, &read)?;
                    }
                    KeyCode::Char('e') => {
                        let Some(skill) = skills.get(self.skills.selection) else {
                            return Ok(());
                        };
                        if let Some(reason) =
                            capability_reason(&snapshot, harness_api::Feature::SkillConfigWrite)
                        {
                            self.skills.feedback = Some(format!("Unavailable · {reason}"));
                            return Ok(());
                        }
                        let Some(enabled) = skill.enabled else {
                            self.skills.feedback =
                                Some(format!("{} reports no enabled state to toggle", skill.name));
                            return Ok(());
                        };
                        let Some(handle) = service
                            .coordinator()
                            .servers()
                            .handle(session.server())
                            .cloned()
                        else {
                            self.skills.feedback = Some("The harness is not attached".to_owned());
                            return Ok(());
                        };
                        self.skills.feedback = None;
                        self.skills.pending = true;
                        effects.skill_config(
                            handle,
                            location.clone(),
                            SkillConfigAction::Enable {
                                name: skill.name.clone(),
                                selector: skill_selector(skill),
                                enabled: !enabled,
                            },
                            session.clone(),
                        );
                    }
                    KeyCode::Char('r') => {
                        if let Some(reason) =
                            capability_reason(&snapshot, harness_api::Feature::SkillExtraRoots)
                        {
                            self.skills.feedback = Some(format!("Unavailable · {reason}"));
                        } else {
                            self.skills.feedback = None;
                            self.skills.mode = SkillsMode::Path {
                                purpose: PathPurpose::Root,
                                editor: Box::new(Editor::new()),
                            };
                        }
                    }
                    _ => {}
                }
            }
            SkillsMode::File(mut file) => match key.code {
                KeyCode::Up => {
                    file.scroll = file.scroll.saturating_sub(1);
                    self.skills.mode = SkillsMode::File(file);
                }
                KeyCode::Down => {
                    file.scroll = file.scroll.saturating_add(1);
                    self.skills.mode = SkillsMode::File(file);
                }
                KeyCode::PageUp => {
                    file.scroll = file.scroll.saturating_sub(10);
                    self.skills.mode = SkillsMode::File(file);
                }
                KeyCode::PageDown => {
                    file.scroll = file.scroll.saturating_add(10);
                    self.skills.mode = SkillsMode::File(file);
                }
                KeyCode::Char('f') => {
                    self.skills.mode = SkillsMode::Path {
                        purpose: PathPurpose::File(file),
                        editor: Box::new(Editor::new()),
                    };
                }
                KeyCode::Char('a') => {
                    if let Some(reason) =
                        capability_reason(&snapshot, harness_api::Feature::SkillActivation)
                    {
                        self.skills.feedback = Some(format!("Unavailable · {reason}"));
                        self.skills.mode = SkillsMode::File(file);
                        return Ok(());
                    }
                    self.skills.feedback = None;
                    self.skills.mode = SkillsMode::Activate(file);
                }
                _ => self.skills.mode = SkillsMode::File(file),
            },
            SkillsMode::Path {
                purpose,
                mut editor,
            } => match key.code {
                KeyCode::Enter => {
                    let path = editor.text().trim().to_owned();
                    if path.is_empty() {
                        self.skills.mode = SkillsMode::Path { purpose, editor };
                        return Ok(());
                    }
                    match purpose {
                        PathPurpose::File(file) => {
                            let read = SkillRead {
                                skill_id: file.skill_id.clone(),
                                name: file.name.clone(),
                                path: path.clone(),
                            };
                            let mut next = file;
                            next.path = path;
                            next.state = FileState::Loading;
                            next.scroll = 0;
                            self.skills.mode = SkillsMode::File(next);
                            dispatch_skill_read(service, effects, &session, &location, &read)?;
                        }
                        PathPurpose::Root => {
                            let mut roots = self.skills.extra_roots.clone();
                            if !roots.iter().any(|root| root == &path) {
                                roots.push(path.clone());
                            }
                            let Some(handle) = service
                                .coordinator()
                                .servers()
                                .handle(session.server())
                                .cloned()
                            else {
                                self.skills.feedback =
                                    Some("The harness is not attached".to_owned());
                                self.skills.mode = SkillsMode::Path {
                                    purpose: PathPurpose::Root,
                                    editor,
                                };
                                return Ok(());
                            };
                            self.skills.feedback = None;
                            self.skills.pending = true;
                            self.skills.mode = SkillsMode::List;
                            effects.skill_config(
                                handle,
                                location.clone(),
                                SkillConfigAction::ExtraRoots { root: path, roots },
                                session.clone(),
                            );
                        }
                    }
                }
                KeyCode::Backspace => {
                    editor.backspace();
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                KeyCode::Delete => {
                    editor.delete();
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                KeyCode::Left => {
                    editor.move_left();
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                KeyCode::Right => {
                    editor.move_right();
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                KeyCode::Home => {
                    editor.home();
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                KeyCode::End => {
                    editor.end();
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                KeyCode::Char(ch)
                    if !ch.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
                {
                    editor.insert(ch.encode_utf8(&mut [0; 4]));
                    self.skills.mode = SkillsMode::Path { purpose, editor };
                }
                _ => self.skills.mode = SkillsMode::Path { purpose, editor },
            },
            SkillsMode::Activate(file) => {
                let resume = match key.code {
                    KeyCode::Enter => Some(false),
                    KeyCode::Char('r') => Some(true),
                    _ => None,
                };
                if let Some(resume) = resume {
                    let target = match service.coordinator().action_target(&session) {
                        Ok(target) => target,
                        Err(reason) => {
                            self.skills.feedback = Some(format!(
                                "The session has no active target to activate in · {reason}"
                            ));
                            self.skills.mode = SkillsMode::File(file);
                            return Ok(());
                        }
                    };
                    let Some(handle) = service
                        .coordinator()
                        .servers()
                        .handle(session.server())
                        .cloned()
                    else {
                        self.skills.feedback = Some("The harness is not attached".to_owned());
                        self.skills.mode = SkillsMode::File(file);
                        return Ok(());
                    };
                    self.skills.pending = true;
                    effects.skill_activate(
                        handle,
                        target,
                        file.skill_id.clone(),
                        file.name.clone(),
                        Some(resume),
                        session,
                    );
                } else {
                    self.skills.mode = SkillsMode::Activate(file);
                }
            }
        }
        Ok(())
    }
}

/// One bounded skill file read, captured so its completion can be matched to
/// the view that requested it.
#[derive(Clone, Debug)]
pub(crate) struct SkillRead {
    pub(crate) skill_id: String,
    pub(crate) name: String,
    pub(crate) path: String,
}

impl SkillRead {
    fn of(file: &SkillFile) -> Self {
        Self {
            skill_id: file.skill_id.clone(),
            name: file.name.clone(),
            path: file.path.clone(),
        }
    }
}

fn dispatch_skill_read(
    service: &ClientService,
    effects: &mut Effects,
    session: &identity::SessionKey,
    location: &str,
    read: &SkillRead,
) -> Result<()> {
    let handle = service
        .coordinator()
        .servers()
        .handle(session.server())
        .cloned()
        .context("the harness is not attached")?;
    effects.skill_read(
        handle,
        location.to_owned(),
        read.skill_id.clone(),
        read.name.clone(),
        read.path.clone(),
        MAX_SKILL_FILE_BYTES,
        session.clone(),
    );
    Ok(())
}

/// The reason one harness feature is unavailable, if it is.
fn capability_reason(
    snapshot: &runtime::ServerSnapshot,
    feature: harness_api::Feature,
) -> Option<String> {
    snapshot
        .capabilities
        .state(feature)
        .reason()
        .map(str::to_owned)
}

impl App {
    /// Settles one bounded skill file read in the view that requested it.
    /// A reply for another skill or path is dropped, never shown as current.
    pub(super) fn complete_skill_file(
        &mut self,
        session: &identity::SessionKey,
        read: &SkillRead,
        result: Result<String, String>,
    ) {
        if self.conversation.session.as_ref() != Some(session) {
            return;
        }
        let SkillsMode::File(file) = &mut self.skills.mode else {
            return;
        };
        if file.skill_id != read.skill_id || file.path != read.path {
            return;
        }
        file.state = match result {
            Ok(text) => FileState::Loaded(text),
            Err(reason) => FileState::Failed(reason),
        };
        file.scroll = 0;
    }

    /// Settles one skill configuration write. An applied write updates the
    /// local extra-root line and clears the feedback; every refusal keeps its
    /// own reason, and an unknown outcome says it may have taken effect.
    pub(super) fn complete_skill_config(
        &mut self,
        session: &identity::SessionKey,
        action: &SkillConfigAction,
        outcome: Result<runtime::SkillWriteOutcome, runtime::RuntimeError>,
    ) {
        if self.conversation.session.as_ref() != Some(session) {
            return;
        }
        self.skills.pending = false;
        let described = action.describe();
        let settled: Result<String, String> = match outcome {
            Ok(runtime::SkillWriteOutcome::Applied { config }) => {
                let message = match action {
                    SkillConfigAction::Enable { enabled, .. } => {
                        let effective = config
                            .as_ref()
                            .map_or(*enabled, |config| config.effective_enabled);
                        format!(
                            "{described} · {}",
                            if effective { "enabled" } else { "disabled" }
                        )
                    }
                    SkillConfigAction::ExtraRoots { roots, .. } => {
                        self.skills.extra_roots = roots.clone();
                        described
                    }
                };
                Ok(message)
            }
            Ok(
                runtime::SkillWriteOutcome::Rejected { reason }
                | runtime::SkillWriteOutcome::NotAdmitted { reason }
                | runtime::SkillWriteOutcome::LocalOverload { reason },
            ) => Err(format!("{described} failed · {reason}")),
            Ok(runtime::SkillWriteOutcome::Unknown { reason }) => {
                Err(format!("{described} may have taken effect · {reason}"))
            }
            Ok(_) => Err(format!("{described} did not settle")),
            Err(error) => Err(format!("{described} failed · {error}")),
        };
        match settled {
            Ok(message) => {
                self.skills.feedback = None;
                self.notice = Notice::info(message);
            }
            Err(message) => self.skills.feedback = Some(message),
        }
    }

    /// Settles one skill activation and returns the overlay to its list.
    pub(super) fn complete_skill_activation(
        &mut self,
        session: &identity::SessionKey,
        name: &str,
        result: Result<(), String>,
    ) {
        if self.conversation.session.as_ref() != Some(session) {
            return;
        }
        self.skills.pending = false;
        if matches!(self.skills.mode, SkillsMode::Activate(_)) {
            self.skills.mode = SkillsMode::List;
        }
        match result {
            Ok(()) => {
                self.skills.feedback = None;
                self.notice = Notice::info(format!("Activated {name}"));
            }
            Err(reason) => {
                self.skills.feedback = Some(format!("Activate {name} failed · {reason}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use client_core::ServerLocality;
    use fake_opencode::server::FakeConfig;
    use fake_opencode::FakeServer;
    use identity::OperationTarget;
    use identity::ServerId;
    use identity::SessionId;
    use identity::SessionKey;
    use profiles::ServerEndpoint;
    use profiles::TransportSecurity;
    use storage_redb::StorageConfig;
    use tempfile::tempdir;
    use tempfile::TempDir;

    use super::catalog_lines;
    use super::file_lines;
    use super::FileState;
    use super::Skills;
    use crate::app::screen::Route;
    use crate::app::screen::Screen;
    use crate::app::shell::app::Completion;
    use crate::app::shell::effects::Effects;
    use crate::service::ClientService;

    fn session_key(server: ServerId) -> SessionKey {
        SessionKey::new(
            server,
            SessionId::try_new("ses_management").expect("session id"),
        )
    }

    /// Waits until the supervisor publishes the session, so a target built
    /// from the snapshot observes the connection and binding it validates.
    async fn wait_for_session(
        service: &ClientService,
        server: ServerId,
        session: &SessionKey,
    ) -> std::sync::Arc<runtime::ServerSnapshot> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(snapshot) = service.snapshot(server) {
                if snapshot.status == runtime::ConnectionStatus::Ready
                    && snapshot
                        .sessions
                        .iter()
                        .any(|summary| &summary.key == session)
                {
                    return snapshot;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the session in the snapshot"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    async fn fixture(config: FakeConfig) -> (FakeServer, TempDir, ClientService, ServerId) {
        let fake = FakeServer::start(config).await.expect("fake server");
        let directory = tempdir().expect("temporary directory");
        let mut service = ClientService::try_new(
            directory.path().join("margarita.redb"),
            StorageConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .expect("service");
        let server = ServerId::new();
        service
            .register_server(
                server,
                ServerEndpoint::parse(&fake.base_url(), TransportSecurity::AllowPlaintext)
                    .expect("endpoint"),
                None,
                None,
                ServerLocality::Local,
            )
            .expect("register the fake server");
        (fake, directory, service, server)
    }

    fn row_text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn a_missing_description_is_named_not_left_empty() {
        let skills = [
            harness_api::SkillSummary {
                id: "sk_1".to_owned(),
                name: "review".to_owned(),
                description: None,
                autoinvoke: false,
                enabled: None,
                scope: None,
                extra: std::collections::BTreeMap::new(),
            },
            harness_api::SkillSummary {
                id: "sk_2".to_owned(),
                name: "deploy".to_owned(),
                description: Some("ship it".to_owned()),
                autoinvoke: true,
                enabled: Some(true),
                scope: None,
                extra: std::collections::BTreeMap::new(),
            },
        ];
        let rows = super::skill_rows(&skills, 0);
        assert!(row_text(&rows[0]).contains("no description"));
        assert!(row_text(&rows[1]).contains("ship it"));
        assert!(row_text(&rows[1]).contains("auto"));
    }

    #[test]
    fn the_catalog_names_unavailable_never_read_empty_and_failed_separately() {
        let unavailable = catalog_lines(Some("no skills"), None, 0);
        assert!(row_text(&unavailable[0]).contains("unavailable"));
        assert!(row_text(&unavailable[0]).contains("no skills"));

        let never = catalog_lines(None, None, 0);
        assert!(row_text(&never[0]).contains("not been read"));

        let empty: runtime::CatalogView<harness_api::SkillSummary> = runtime::CatalogView {
            status: runtime::CatalogStatus::Loaded,
            items: std::sync::Arc::from([]),
        };
        let empty = catalog_lines(None, Some(&empty), 0);
        assert!(row_text(&empty[0]).contains("No skills"));

        let failed: runtime::CatalogView<harness_api::SkillSummary> = runtime::CatalogView {
            status: runtime::CatalogStatus::Failed {
                message: "boom".to_owned(),
            },
            items: std::sync::Arc::from([]),
        };
        let failed = catalog_lines(None, Some(&failed), 0);
        assert!(row_text(&failed[0]).contains("failed"));
        assert!(row_text(&failed[0]).contains("boom"));
    }

    #[test]
    fn the_file_view_distinguishes_empty_loading_failure_and_text() {
        let empty = file_lines(&FileState::Loaded(String::new()), "SKILL.md");
        assert!(row_text(&empty[0]).contains("empty"));
        let loading = file_lines(&FileState::Loading, "SKILL.md");
        assert!(row_text(&loading[0]).contains("Reading"));
        let failed = file_lines(&FileState::Failed("no such file".to_owned()), "SKILL.md");
        assert!(row_text(&failed[0]).contains("failed"));
        assert!(row_text(&failed[0]).contains("no such file"));
        let text = file_lines(
            &FileState::Loaded(
                "one
two
"
                .to_owned(),
            ),
            "SKILL.md",
        );
        assert_eq!(text.len(), 2);
    }

    #[test]
    fn esc_walks_back_one_level_and_then_restores_the_base() {
        let mut screen = Screen::new(false);
        screen.route = Route::Conversation;
        screen.base_for_overlay();
        screen.route = Route::Skills;
        let mut skills = Skills::new();
        skills.mode = super::SkillsMode::Activate(super::SkillFile {
            skill_id: "sk_1".to_owned(),
            name: "review".to_owned(),
            path: "SKILL.md".to_owned(),
            state: FileState::Loaded(String::new()),
            scroll: 0,
        });
        assert!(skills.escape(&mut screen));
        assert!(matches!(skills.mode, super::SkillsMode::File(_)));
        assert!(skills.escape(&mut screen));
        assert!(matches!(skills.mode, super::SkillsMode::List));
        assert!(
            matches!(screen.route, Route::Skills),
            "the list still owns the overlay"
        );
        assert!(skills.escape(&mut screen));
        assert!(
            matches!(screen.route, Route::Conversation),
            "the list restores the base"
        );
    }

    #[tokio::test]
    async fn a_skill_file_read_returns_the_bounded_body() {
        let (fake, _directory, service, server) = fixture(FakeConfig::default()).await;
        let mut effects = Effects::new();
        let handle = service
            .coordinator()
            .servers()
            .handle(server)
            .cloned()
            .expect("server handle");
        effects.skill_read(
            handle,
            "/work".to_owned(),
            "sk_1".to_owned(),
            "review".to_owned(),
            "SKILL.md".to_owned(),
            super::MAX_SKILL_FILE_BYTES,
            session_key(server),
        );
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::SkillFile { read, result, .. } = completion else {
            panic!("expected a skill file completion");
        };
        assert_eq!(read.path, "SKILL.md");
        assert_eq!(
            result.expect("read"),
            "# Review\n\nRead the diff before approving.\n"
        );
        let state = fake.state();
        let locked = state.lock().await;
        assert_eq!(
            locked.skill_file_reads,
            [("/work".to_owned(), "sk_1".to_owned(), "SKILL.md".to_owned())]
        );
        drop(locked);
        fake.shutdown();
    }

    #[tokio::test]
    async fn activating_a_skill_sends_the_resume_choice() {
        let config = FakeConfig {
            sessions: vec![serde_json::json!({
                "id": "ses_management",
                "projectID": "prj_shared",
                "agent": "build",
                "model": {"id": "model", "providerID": "provider"},
                "cost": 0.0,
                "tokens": {
                    "input": 0, "output": 0, "reasoning": 0,
                    "cache": {"read": 0, "write": 0}
                },
                "time": {"created": 1.0, "updated": 2.0},
                "title": "Management",
                "location": {"directory": "/work"},
                "outcome": "succeeded"
            })],
            ..FakeConfig::default()
        };
        let (fake, _directory, service, server) = fixture(config).await;
        let mut effects = Effects::new();
        let session = session_key(server);
        let snapshot = wait_for_session(&service, server, &session).await;
        let summary = snapshot
            .sessions
            .iter()
            .find(|summary| summary.key == session)
            .expect("the session is in the snapshot");
        let target = OperationTarget::new(session.clone(), summary.binding, snapshot.epoch);
        let handle = service
            .coordinator()
            .servers()
            .handle(server)
            .cloned()
            .expect("server handle");
        effects.skill_activate(
            handle,
            target,
            "sk_1".to_owned(),
            "review".to_owned(),
            Some(true),
            session,
        );
        let completion = effects
            .join_next()
            .await
            .expect("task")
            .expect("completion");
        let Completion::SkillActivated { result, .. } = completion else {
            panic!("expected a skill activation completion");
        };
        assert_eq!(result, Ok(()));
        let state = fake.state();
        let locked = state.lock().await;
        assert_eq!(locked.skill_activations.len(), 1);
        assert_eq!(
            locked.skill_activations[0].1,
            serde_json::json!({"id": "sk_1", "resume": true})
        );
        drop(locked);
        fake.shutdown();
    }
}

#[cfg(test)]
mod adopt_tests {
    use super::extra_roots_line;
    use super::skill_selector;
    use super::PathPurpose;
    use super::Skills;
    use super::SkillsMode;
    use crate::app::screen::Route;
    use crate::app::screen::Screen;
    use harness_api::SkillSelector;
    use harness_api::SkillSummary;

    fn skill(name: &str, id: &str) -> SkillSummary {
        SkillSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            description: None,
            autoinvoke: false,
            enabled: Some(true),
            scope: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn the_extra_roots_line_is_one_line_and_absent_when_empty() {
        assert_eq!(extra_roots_line(&[]), None);
        assert_eq!(
            extra_roots_line(&["/a/skills".to_owned(), "/b/skills".to_owned()]),
            Some("Extra roots · /a/skills, /b/skills".to_owned())
        );
    }

    #[test]
    fn a_reset_keeps_the_configured_roots() {
        let mut skills = Skills::new();
        skills.extra_roots = vec!["/a/skills".to_owned()];
        skills.reset();
        assert_eq!(skills.extra_roots, ["/a/skills"]);
    }

    #[test]
    fn the_selector_uses_the_name_and_falls_back_to_the_path() {
        assert_eq!(
            skill_selector(&skill("review", "/fake/SKILL.md")),
            SkillSelector::Name("review".to_owned())
        );
        assert_eq!(
            skill_selector(&skill("", "/fake/SKILL.md")),
            SkillSelector::Path("/fake/SKILL.md".to_owned())
        );
    }

    #[test]
    fn the_root_editor_escapes_to_the_list_and_then_to_the_base() {
        let mut screen = Screen::new(false);
        screen.route = Route::Conversation;
        screen.base_for_overlay();
        screen.route = Route::Skills;
        let mut skills = Skills::new();
        skills.mode = SkillsMode::Path {
            purpose: PathPurpose::Root,
            editor: Box::new(crate::editor::Editor::new()),
        };
        assert!(skills.escape(&mut screen));
        assert!(matches!(skills.mode, SkillsMode::List));
        assert!(matches!(screen.route, Route::Skills));
        assert!(skills.escape(&mut screen));
        assert!(matches!(screen.route, Route::Conversation));
    }
}
