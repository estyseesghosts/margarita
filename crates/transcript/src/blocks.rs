//! Tool, group and shell blocks laid out like the reference transcript.
//!
//! Core hands Margarita one routine row per activity burst. The reference
//! (`margarita/src/domain/transcript.ts`, `foldAssistant`) folds that burst
//! into separate nodes: failures stand alone, edit and inspection runs split,
//! a lone edit keeps its diff on its own row, and Detailed lists every call.
//! This module performs that fold locally and paints each node the way
//! `margarita/src/ui/transcript-view.tsx` does, one blank row before each.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use presentation::PresentationRow;
use presentation::RowNode;
use projection::DiffLineKind;
use projection::DiffPreview;
use projection::ItemStatus;
use projection::ToolCategory;
use projection::ToolChild;
use projection::TranscriptItemId;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;

use super::Hit;
use super::LayoutLine;
use super::LiveSlot;
use margarita_ui::theme;

/// Preview row budgets from `previewBudgets` in the reference domain.
const COMPACT_OUTPUT_ROWS: usize = 3;
const DETAILED_OUTPUT_ROWS: usize = 48;
const COMPACT_SHELL_ROWS: usize = 20;
const DETAILED_SHELL_ROWS: usize = 60;
const COMPACT_DIFF_ROWS: usize = 16;
const DETAILED_DIFF_ROWS: usize = 64;
/// `maxInlinePreviewRows`: the ceiling once the user expands one item.
const EXPANDED_ROWS: usize = 100;
/// Aggregate ceiling on body rows painted inside one expanded group page.
/// Titles are always painted so every child on the page stays reachable;
/// bodies stop at this budget with a one-line omission notice instead of
/// compounding per child (10 children x their own budgets).
const GROUP_BODY_ROWS: usize = 12;

/// Whether a block is laid out in the Compact or the Detailed mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Mode {
    Compact,
    Detailed,
}

/// Local disclosure state and the live facts a block needs.
pub(super) struct Context<'a> {
    pub width: usize,
    pub mode: Mode,
    /// Groups the user opened, keyed by their first call.
    pub groups: &'a BTreeSet<TranscriptItemId>,
    /// Calls the user opened.
    pub tools: &'a BTreeSet<TranscriptItemId>,
    /// Selected nested-child page per folded group, keyed by the group's
    /// first call, when the user paged explicitly with `[`/`]`. A group
    /// with no entry keeps its default page: the first page holding a
    /// running call, else page 0. Failed calls never reach a group page
    /// — the row builder excludes them and they paint standalone.
    pub child_pages: &'a BTreeMap<TranscriptItemId, usize>,
    /// Whether the live shell call has run long enough to be backgrounded.
    pub background_hint: bool,
    /// First-seen Running instants per child id (C2-09 tails).
    pub running_seen: &'a std::collections::HashMap<TranscriptItemId, std::time::Instant>,
    /// Whether the agent is still at work on the last run of calls here, so
    /// its entry stays live between two calls.
    pub working: bool,
    /// Retained size for this row's shell entry, when known.
    pub shell_size: Option<u64>,
}

/// Formats a retained shell size: B below 1 KB, then KB/MB with one decimal.
#[must_use]
pub(super) fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Live tail rows for a running tool-call shell seen for at least 2 s:
/// last five non-empty body lines, a status row, and the background hint.
/// Only the budgeted tail lines are sanitized; the count walks raw lines.
fn shell_tail_lines(lines: &mut Vec<LayoutLine>, child: &ToolChild, context: &Context<'_>) {
    if ToolCategory::from(child.kind) != ToolCategory::Shell {
        return;
    }
    let seen = context.running_seen.get(&child.id).copied();
    let Some(seen) = seen else { return };
    if seen.elapsed() < super::BACKGROUND_HINT_AFTER {
        return;
    }
    let dim = Style::default().fg(theme::DIM);
    let filled_count = child
        .body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let elapsed = LiveSlot::Elapsed(child.id.clone());
    if filled_count == 0 {
        // The elapsed label is a placeholder span; paint writes it.
        push_live(
            lines,
            vec![
                Span::styled(super::clip("      Running… ", context.width), dim),
                Span::styled("", dim),
            ],
            None,
            Some(elapsed),
        );
    } else {
        let mut tail: Vec<String> = Vec::new();
        for line in child.body.lines().rev() {
            if tail.len() >= 5 {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let sanitized = super::sanitize(line);
            if sanitized.trim().is_empty() {
                continue;
            }
            tail.push(sanitized);
        }
        tail.reverse();
        for line in &tail {
            push(
                lines,
                super::clip(&format!("      {line}"), context.width),
                dim,
                None,
            );
        }
        let status = if child.truncated {
            format!("      ~{filled_count} lines · ")
        } else {
            format!("      +{filled_count} lines · ")
        };
        push_live(
            lines,
            vec![
                Span::styled(super::clip(&status, context.width), dim),
                Span::styled("", dim),
            ],
            None,
            Some(elapsed),
        );
    }
    push(
        lines,
        super::clip("      (ctrl+b to run in background)", context.width),
        dim,
        None,
    );
}
/// Splits a core tool label into (name, arguments, counts).
/// "Shell cargo test" -> ("Shell", Some("cargo test"), None)
/// "Edit src/a.rs  +3 -1" -> ("Edit", Some("src/a.rs"), Some("+3 -1"))
/// "glob" -> ("glob", None, None)
fn split_label(label: &str) -> (&str, Option<&str>, Option<&str>) {
    let first = label.lines().next().unwrap_or_default();
    let first = first.trim_end();
    let (name, rest) = match first.find(' ') {
        Some(index) => (&first[..index], first[index..].trim_start_matches(' ')),
        None => (first, ""),
    };
    if name.is_empty() || rest.is_empty() {
        return (name, None, None);
    }
    // Counts: a trailing two-space run plus text starting with + or -.
    if let Some(index) = rest.rfind("  ") {
        let tail = &rest[index + 2..];
        if tail.starts_with('+') || tail.starts_with('-') {
            let args = rest[..index].trim_end();
            return (
                name,
                if args.is_empty() { None } else { Some(args) },
                Some(tail.trim_end()),
            );
        }
    }
    (name, Some(rest), None)
}

/// Lays out a routine burst (or a single activity call) as reference nodes.
#[must_use]
pub(super) fn routine(row: &PresentationRow, context: &Context<'_>) -> Vec<LayoutLine> {
    let mut lines = Vec::new();
    let nodes = row.nodes(context.mode == Mode::Detailed);
    let last = nodes.len().saturating_sub(1);
    for (position, node) in nodes.into_iter().enumerate() {
        match node {
            RowNode::Call(index) => tool_block(&mut lines, &row.children[index], context),
            RowNode::Group(range) => {
                let children: Vec<&ToolChild> = row.children[range].iter().collect();
                let working = context.working && position == last;
                group_block(&mut lines, &children, working, context);
            }
            RowNode::Agents(range) => {
                let children: Vec<&ToolChild> = row.children[range].iter().collect();
                agents_block(&mut lines, &children, context);
            }
            RowNode::Edits(range) => {
                let children: Vec<&ToolChild> = row.children[range].iter().collect();
                edits_block(&mut lines, &children, context);
            }
        }
    }
    lines
}

/// Whether any call on this row is opened locally, so its layout cannot be
/// served from the content-revision cache.
#[must_use]
pub(super) fn locally_expanded(row: &PresentationRow, context: &Context<'_>) -> bool {
    row.children
        .iter()
        .any(|child| context.groups.contains(&child.id) || context.tools.contains(&child.id))
}

fn phrases(children: &[&ToolChild], running: bool) -> Vec<Phrase> {
    let mut buckets: Vec<(ToolCategory, usize)> = Vec::new();
    for child in children {
        let category = ToolCategory::from(child.kind);
        match buckets.iter_mut().find(|(known, _)| *known == category) {
            Some((_, count)) => *count += 1,
            None => buckets.push((category, 1)),
        }
    }
    buckets
        .into_iter()
        .map(|(category, count)| phrase(category, count, running))
        .collect()
}

struct Phrase {
    verb: &'static str,
    count: usize,
    noun: &'static str,
}

/// `strings.transcript.tools`: running present tense per category, past tense
/// when the group is done. Nouns and plurals stay as they were.
fn phrase(category: ToolCategory, count: usize, running: bool) -> Phrase {
    let (run_verb, done_verb, one, many) = match category {
        ToolCategory::Read => ("Reading", "Read", "file", "files"),
        ToolCategory::Search => ("Searching for", "Searched for", "pattern", "patterns"),
        ToolCategory::Edit => ("Editing", "Edited", "file", "files"),
        ToolCategory::Shell => ("Running", "Ran", "shell command", "shell commands"),
        ToolCategory::Code => ("Running", "Ran", "code script", "code scripts"),
        ToolCategory::Web => ("Fetching", "Fetched", "page", "pages"),
        ToolCategory::Delegate => ("Delegating", "Delegated", "task", "tasks"),
        // Margarita has no configured MCP server list, so an unknown name is
        // honestly external rather than attributed to a server.
        ToolCategory::Other => ("Calling", "Called", "external tool", "external tools"),
    };
    Phrase {
        verb: if running { run_verb } else { done_verb },
        count,
        noun: if count == 1 { one } else { many },
    }
}

/// The summary line spans: three leading spaces, then per phrase a DIM verb,
/// a bold TEXT_STRONG count and a DIM noun, joined by `", "`. Later verbs are
/// lowercased. A running group ends with a single `…`.
fn summary_spans(children: &[&ToolChild], running: bool) -> Vec<Span<'static>> {
    let dim = Style::default().fg(theme::DIM);
    let bold = Style::default()
        .fg(theme::TEXT_STRONG)
        .add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled("   ", dim)];
    for (index, phrase) in phrases(children, running).into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(", ", dim));
        }
        let verb = if index == 0 {
            phrase.verb.to_owned()
        } else {
            phrase.verb.to_lowercase()
        };
        spans.push(Span::styled(verb, dim));
        spans.push(Span::styled(" ", dim));
        spans.push(Span::styled(phrase.count.to_string(), bold));
        spans.push(Span::styled(format!(" {}", phrase.noun), dim));
    }
    if running {
        spans.push(Span::styled("…", dim));
    }
    spans
}

fn status_label(status: ItemStatus) -> &'static str {
    match status {
        ItemStatus::Failed => "failed",
        ItemStatus::TimedOut => "timed out",
        ItemStatus::Unknown => "unknown",
        ItemStatus::Completed => "done",
        ItemStatus::Running => "running",
        ItemStatus::None | ItemStatus::Marker => "pending",
    }
}

fn blank(lines: &mut Vec<LayoutLine>) {
    push(lines, String::new(), Style::default(), None);
}

fn push(lines: &mut Vec<LayoutLine>, text: String, style: Style, hit: Option<Hit>) {
    let start = lines.len();
    lines.push(LayoutLine {
        spans: vec![Span::styled(text, style)],
        start,
        hit,
        live: None,
    });
}

fn push_spans(lines: &mut Vec<LayoutLine>, spans: Vec<Span<'static>>, hit: Option<Hit>) {
    push_live(lines, spans, hit, None);
}

/// Pushes a line whose clock-dependent span is left for paint to fill.
fn push_live(
    lines: &mut Vec<LayoutLine>,
    spans: Vec<Span<'static>>,
    hit: Option<Hit>,
    live: Option<LiveSlot>,
) {
    let start = lines.len();
    lines.push(LayoutLine {
        spans,
        start,
        hit,
        live,
    });
}

/// The dot's colour when the status settles. `None` means the dot pulses,
/// and paint chooses its colour from the clock.
pub(super) fn settled_dot(status: ItemStatus) -> Option<ratatui::style::Color> {
    match status {
        ItemStatus::Completed => Some(theme::SUCCESS),
        ItemStatus::Failed | ItemStatus::TimedOut => Some(theme::ERROR),
        ItemStatus::Unknown => Some(theme::DIM),
        ItemStatus::Running | ItemStatus::None | ItemStatus::Marker => None,
    }
}

/// The dot's layout style and, when it pulses, the slot paint fills.
fn dot_style(status: ItemStatus) -> (Style, Option<LiveSlot>) {
    match settled_dot(status) {
        Some(color) => (Style::default().fg(color), None),
        None => (Style::default(), Some(LiveSlot::Dot(status))),
    }
}

fn is_delegate(child: &ToolChild) -> bool {
    ToolCategory::from(child.kind) == ToolCategory::Delegate
        || child.name.eq_ignore_ascii_case("delegate")
}

/// Inline agent tree for consecutive Compact delegate launches (C2-10).
fn agents_block(lines: &mut Vec<LayoutLine>, children: &[&ToolChild], context: &Context<'_>) {
    let Some(first) = children.first() else {
        return;
    };
    blank(lines);
    let expanded = context.groups.contains(&first.id);
    let any_running = children
        .iter()
        .any(|child| child.status == ItemStatus::Running);
    let failed = children
        .iter()
        .filter(|child| child.status == ItemStatus::Failed)
        .count();
    let (dot, dot_live) = if failed > 0 {
        (Style::default().fg(theme::ERROR), None)
    } else if any_running {
        dot_style(ItemStatus::Running)
    } else {
        (Style::default().fg(theme::SUCCESS), None)
    };
    let mut label = if any_running {
        format!("{} background agents launched…", children.len())
    } else {
        format!("{} agents finished", children.len())
    };
    if failed > 0 {
        label.push_str(&format!(" · {failed} failed"));
    }
    let bold = Style::default()
        .fg(theme::TEXT_STRONG)
        .add_modifier(Modifier::BOLD);
    push_live(
        lines,
        vec![
            Span::styled("● ", dot),
            Span::styled(super::clip(&label, context.width.saturating_sub(2)), bold),
        ],
        Some(Hit::Group(first.id.clone())),
        dot_live,
    );
    if expanded {
        for child in children {
            push_title(lines, child, context, "   ");
            if child.status == ItemStatus::Completed && is_delegate(child) {
                push(
                    lines,
                    super::clip("     ⎿  Done", context.width),
                    Style::default().fg(theme::DIM),
                    None,
                );
            }
        }
        return;
    }
    let total = children.len();
    for (index, child) in children.iter().enumerate() {
        let branch = if index + 1 == total {
            "└─ "
        } else {
            "├─ "
        };
        let label = super::sanitize(child.label.lines().next().unwrap_or_default());
        let (_, subject, _) = split_label(&label);
        let subject = format!("Agent {}", subject.unwrap_or(&label));
        // Completed delegates read "finished", never the generic "done".
        let status = match child.status {
            ItemStatus::Completed => "finished",
            other => status_label(other),
        };
        let failed = child.status == ItemStatus::Failed;
        // A failed agent's marker goes red; its error text stays in the
        // normal text color rather than recoloring the row.
        let status_style = if failed {
            Style::default().fg(theme::TEXT)
        } else {
            Style::default().fg(theme::DIM)
        };
        let prefix = format!("     {branch}");
        let used = super::display_width(&prefix);
        // Reserve the separator and status suffix before clipping the
        // subject; when they cannot fit, the subject takes the whole row
        // and the suffix is omitted instead of overflowing.
        let suffix_width = 3 + super::display_width(status);
        let prefix_style = if failed {
            Style::default().fg(theme::ERROR)
        } else {
            Style::default().fg(theme::DIM)
        };
        let mut row_spans = vec![Span::styled(prefix, prefix_style)];
        if context.width >= used + suffix_width {
            let fitted = super::clip(&subject, context.width - used - suffix_width);
            row_spans.push(Span::styled(fitted, Style::default().fg(theme::TEXT)));
            row_spans.push(Span::styled(" · ", Style::default().fg(theme::DIM)));
            row_spans.push(Span::styled(status.to_owned(), status_style));
        } else {
            let fitted = super::clip(&subject, context.width.saturating_sub(used));
            row_spans.push(Span::styled(fitted, Style::default().fg(theme::TEXT)));
        }
        push_spans(lines, super::fit_spans(row_spans, context.width), None);
    }
}

/// Cells before a branch's text: the agent tree's indent and branch.
const BRANCH_WIDTH: usize = 8;
/// Narrowest row that still leaves a diff readable beside its branch.
const EDIT_TREE_MIN_WIDTH: usize = 28;

/// Edits in a row as one tree in the shape of the agent tree: a branch for
/// each changed file with its line counts, and its diff hanging below it.
/// Opening the heading opens every diff; opening a branch opens its call's.
fn edits_block(lines: &mut Vec<LayoutLine>, children: &[&ToolChild], context: &Context<'_>) {
    let Some(first) = children.first() else {
        return;
    };
    let branches: Vec<(&ToolChild, Option<&DiffPreview>)> = children
        .iter()
        .flat_map(|child| {
            let whole = child.diffs.is_empty().then_some((*child, None));
            let files = child.diffs.iter().map(|diff| (*child, Some(diff)));
            whole.into_iter().chain(files)
        })
        .collect();
    let files: BTreeSet<String> = branches
        .iter()
        .map(|(child, diff)| edited_path(child, *diff))
        .collect();
    let running = children
        .iter()
        .any(|child| child.status == ItemStatus::Running);
    let phrase = phrase(ToolCategory::Edit, files.len(), running);
    let label = format!(
        "{} {} {}{}",
        phrase.verb,
        phrase.count,
        phrase.noun,
        if running { "…" } else { "" }
    );
    blank(lines);
    let (dot, live) = dot_style(if running {
        ItemStatus::Running
    } else {
        ItemStatus::Completed
    });
    let bold = Style::default()
        .fg(theme::TEXT_STRONG)
        .add_modifier(Modifier::BOLD);
    push_live(
        lines,
        super::fit_spans(
            vec![Span::styled("● ", dot), Span::styled(label, bold)],
            context.width,
        ),
        Some(Hit::Group(first.id.clone())),
        live,
    );

    let opened: BTreeSet<TranscriptItemId> = if context.groups.contains(&first.id) {
        children.iter().map(|child| child.id.clone()).collect()
    } else {
        context.tools.clone()
    };
    let inner = Context {
        width: context.width.saturating_sub(BRANCH_WIDTH),
        tools: &opened,
        ..*context
    };
    let total = branches.len();
    for (index, (child, diff)) in branches.into_iter().enumerate() {
        let last = index + 1 == total;
        branch_title(lines, child, diff, last, context);
        let Some(diff) = diff else { continue };
        let mut body = Vec::new();
        if context.width < EDIT_TREE_MIN_WIDTH {
            diff_rows(&mut body, child, diff, context);
        } else {
            diff_rows(&mut body, child, diff, &inner);
            let rail = if last { "        " } else { "     │  " };
            for line in &mut body {
                let rail = Span::styled(rail, Style::default().fg(theme::DIM));
                line.spans.insert(0, rail);
            }
        }
        for mut line in body {
            line.start = lines.len();
            lines.push(line);
        }
    }
}

/// The path one branch of an edit tree names.
fn edited_path(child: &ToolChild, diff: Option<&DiffPreview>) -> String {
    let path = diff
        .and_then(|diff| diff.path.as_deref())
        .or(split_label(&child.label).1)
        .unwrap_or("file");
    super::sanitize(path)
}

/// `├─ path · +3 −1`. The counts are dropped before the path is.
fn branch_title(
    lines: &mut Vec<LayoutLine>,
    child: &ToolChild,
    diff: Option<&DiffPreview>,
    last: bool,
    context: &Context<'_>,
) {
    let dim = Style::default().fg(theme::DIM);
    let branch = if last { "     └─ " } else { "     ├─ " };
    let mut suffix = Vec::new();
    if let Some(diff) = diff {
        suffix.push(Span::styled(" · ", dim));
        suffix.push(Span::styled(
            format!("+{}", diff.additions),
            Style::default().fg(theme::SUCCESS),
        ));
        suffix.push(Span::styled(
            format!(" −{}", diff.deletions),
            Style::default().fg(theme::ERROR),
        ));
    } else if child.status == ItemStatus::Running {
        suffix.push(Span::styled(" · running", dim));
    }
    let suffix_width: usize = suffix
        .iter()
        .map(|span| super::display_width(&span.content))
        .sum();
    let mut room = context.width.saturating_sub(BRANCH_WIDTH);
    if room >= suffix_width + 8 {
        room -= suffix_width;
    } else {
        suffix.clear();
    }
    let mut spans = vec![
        Span::styled(branch, dim),
        Span::styled(
            super::clip(&edited_path(child, diff), room),
            Style::default().fg(theme::TEXT),
        ),
    ];
    spans.extend(suffix);
    push_spans(
        lines,
        super::fit_spans(spans, context.width),
        Some(Hit::Tool(child.id.clone())),
    );
}

/// One run of calls as one entry. While the agent works it shows the current
/// call and is rewritten in place for the next; afterwards it sums the run up.
/// Opening it lists every call.
fn group_block(
    lines: &mut Vec<LayoutLine>,
    children: &[&ToolChild],
    working: bool,
    context: &Context<'_>,
) {
    let Some(first) = children.first() else {
        return;
    };
    let key = Hit::Group(first.id.clone());
    let expanded = context.groups.contains(&first.id);
    let running = children
        .iter()
        .any(|child| child.status == ItemStatus::Running);
    blank(lines);
    if !expanded && (running || working) {
        current_call(lines, children, &key, context);
        return;
    }
    for line in super::wrap_spans(
        summary_spans(children, running),
        context.width,
        GROUP_INDENT,
        usize::MAX,
    ) {
        push_spans(lines, line, Some(key.clone()));
    }
    if !expanded {
        return;
    }
    let page_size = super::CHILD_PAGE_SIZE.max(1);
    let pages = children.len().div_ceil(page_size).max(1);
    let page = displayed_child_page(
        children.iter().copied(),
        page_size,
        context.child_pages.get(&first.id).copied(),
    );
    let start = page * page_size;
    let page_children = &children[start..(start + page_size).min(children.len())];
    let mut body_rows = 0usize;
    let mut omitted_bodies = 0usize;
    // (rows shown, rows available) of the one body the budget cut
    // mid-way; silent truncation must never pass for a complete body.
    let mut truncated: Option<(usize, usize)> = None;
    for child in page_children {
        let open = context.tools.contains(&child.id) || child.status == ItemStatus::Failed;
        push_title(lines, child, context, "   ");
        if !open {
            continue;
        }
        // Bodies share one aggregate budget: every title on the page is
        // painted, but a body that would cross the budget is truncated and
        // the rest are omitted with a single notice below.
        let mut body: Vec<LayoutLine> = Vec::new();
        tool_body(&mut body, child, context, true, "   ");
        if body.is_empty() {
            continue;
        }
        let remaining = GROUP_BODY_ROWS.saturating_sub(body_rows);
        if remaining == 0 {
            omitted_bodies += 1;
            continue;
        }
        // Only a body that paints nothing counts as omitted; a body
        // truncated by the remaining budget is partially shown and is
        // signalled separately below instead of counted as omitted.
        let taken = remaining.min(body.len());
        if taken < body.len() {
            truncated = Some((taken, body.len()));
        }
        body_rows += taken;
        let base = lines.len();
        for (offset, mut line) in body.into_iter().take(taken).enumerate() {
            line.start = base + offset;
            lines.push(line);
        }
    }
    if omitted_bodies > 0 || truncated.is_some() {
        let mut notice = String::from("   …");
        if let Some((shown, total)) = truncated {
            notice.push_str(&format!(" body truncated: {shown} of {total} rows shown"));
        }
        if omitted_bodies > 0 {
            if truncated.is_some() {
                notice.push(';');
            }
            notice.push_str(&format!(" +{omitted_bodies} bodies omitted"));
        }
        notice.push_str(" (row budget)");
        push(
            lines,
            super::clip(&notice, context.width),
            Style::default().fg(theme::DIM),
            None,
        );
    }
    // A lone page needs no footer unless bodies were omitted; multipage
    // groups always report the page so the `[`/`]` hint has context.
    if pages > 1 || omitted_bodies > 0 {
        let mut footer = format!(
            "   showing {} of {} nested calls",
            page_children.len(),
            children.len()
        );
        if pages > 1 {
            footer.push_str(&format!(" · page {}/{} · [/] page", page + 1, pages));
        }
        push(
            lines,
            super::clip(&footer, context.width),
            Style::default().fg(theme::DIM),
            None,
        );
    }
}

/// The nested-child page actually on screen for one call list: the
/// explicit `[`/`]` selection when present, else the default page,
/// clamped to the page count. The painter and the `page_children` pager
/// both route through here so a key always moves from the displayed
/// page instead of from a stale assumed page 0.
pub(super) fn displayed_child_page<'a>(
    children: impl Iterator<Item = &'a ToolChild> + Clone,
    page_size: usize,
    explicit: Option<usize>,
) -> usize {
    let page_size = page_size.max(1);
    let pages = children.clone().count().div_ceil(page_size).max(1);
    explicit
        .unwrap_or_else(|| default_child_page(children, page_size))
        .min(pages - 1)
}

/// Default page when the user has not paged explicitly: the first page
/// holding a running call, else page 0. There is no failure branch:
/// the row builder excludes `Failed` children from a folded group and
/// `fold` emits them as standalone tool rows, so a failure is visible
/// on every page and never needs paging priority inside a group.
fn default_child_page<'a>(
    children: impl Iterator<Item = &'a ToolChild>,
    page_size: usize,
) -> usize {
    children
        .enumerate()
        .find(|(_, child)| child.status == ItemStatus::Running)
        .map_or(0, |(index, _)| index / page_size.max(1))
}

/// Lines of a command the live entry shows before it is cut.
const CURRENT_CALL_ROWS: usize = 5;

/// The live form of a run: what the agent is doing now, over the command or
/// target it is doing it to. Between two calls the last one stays up.
fn current_call(
    lines: &mut Vec<LayoutLine>,
    children: &[&ToolChild],
    key: &Hit,
    context: &Context<'_>,
) {
    // A call whose input is still arriving has nothing to show yet, so the
    // one before it stays up until it does.
    let known = |child: &&&ToolChild| split_label(&child.label).1.is_some();
    let Some(child) = children
        .iter()
        .rev()
        .filter(known)
        .find(|child| child.status == ItemStatus::Running)
        .or_else(|| children.iter().rev().find(known))
        .or(children.last())
    else {
        return;
    };
    let (dot, mut live) = dot_style(ItemStatus::Running);
    let mut heading = vec![Span::styled("● ", dot)];
    match current_heading(child) {
        Some(text) => heading.push(Span::styled(text, Style::default().fg(theme::TEXT))),
        // The dot takes the place of the summary's indent.
        None => heading.extend(summary_spans(children, true).into_iter().skip(1)),
    }
    for line in super::wrap_spans(heading, context.width, 2, COMPACT_TITLE_ROWS) {
        push_live(lines, line, Some(key.clone()), live.take());
    }

    let dim = Style::default().fg(theme::DIM);
    let shell = ToolCategory::from(child.kind) == ToolCategory::Shell;
    let target = match child.command.as_deref() {
        Some(command) => Some(command),
        None => split_label(&child.label).1,
    };
    let mut left = CURRENT_CALL_ROWS;
    let mut lead = if shell { "  ⎿  $ " } else { "  ⎿  " };
    let source = target.unwrap_or_default();
    let mut texts = source
        .lines()
        .filter(|line| !line.trim().is_empty())
        .peekable();
    while let Some(text) = texts.next() {
        let mut text = format!("{lead}{}", super::sanitize(text));
        if left == 1 && texts.peek().is_some() {
            text.push('…');
        }
        for line in super::wrap_spans(vec![Span::styled(text, dim)], context.width, 5, left) {
            push_spans(lines, line, Some(key.clone()));
            left -= 1;
        }
        if left == 0 {
            break;
        }
        lead = "     ";
    }
    if child.status == ItemStatus::Running {
        shell_tail_lines(lines, child, context);
    }
}

/// What a call is doing, in words: the agent's own description, else the
/// category's verb with its target. A shell with no description has none.
fn current_heading(child: &ToolChild) -> Option<String> {
    if let Some(description) = &child.description {
        return Some(super::sanitize(description));
    }
    let category = ToolCategory::from(child.kind);
    let (name, target, _) = split_label(&child.label);
    match category {
        ToolCategory::Shell | ToolCategory::Code => None,
        ToolCategory::Other => Some(format!("Calling {}", super::sanitize(name))),
        _ => target.map(|target| {
            let verb = phrase(category, 1, true).verb;
            format!("{verb} {}", super::sanitize(target))
        }),
    }
}

/// Leading spaces of a group summary, kept on its wrapped lines.
const GROUP_INDENT: usize = 3;
/// Room for a title that is wrapped rather than fitted.
const UNFITTED: usize = usize::MAX / 2;
/// Lines a call title may wrap to before it is cut in the compact view.
const COMPACT_TITLE_ROWS: usize = 3;

/// Pushes the title of one call, wrapped under its own text. Every line
/// opens the call; only the first carries the status dot.
fn push_title(lines: &mut Vec<LayoutLine>, child: &ToolChild, context: &Context<'_>, prefix: &str) {
    let hit = Some(Hit::Tool(child.id.clone()));
    let indent = super::display_width(prefix) + 2;
    let rows = if context.mode == Mode::Detailed || context.tools.contains(&child.id) {
        usize::MAX
    } else {
        COMPACT_TITLE_ROWS
    };
    let spans = if context.width < indent + 8 {
        title_spans(child, context.width, prefix)
    } else {
        title_spans(child, UNFITTED, prefix)
    };
    let mut live = dot_style(child.status).1;
    for line in super::wrap_spans(spans, context.width, indent, rows) {
        push_live(lines, line, hit.clone(), live.take());
    }
}

/// The `● Name(args)` title spans for one call, fitted to `width` cells.
/// `prefix` is prepended untouched (three spaces in an expanded group), so a
/// focusable line still begins with exactly that prefix. Argument text is
/// clipped against a budget that reserves the closing paren and any counts
/// suffix; when even the suffix cannot fit, it is dropped rather than
/// overflowing the row.
fn title_spans(child: &ToolChild, width: usize, prefix: &str) -> Vec<Span<'static>> {
    let bullet_text = format!("{prefix}● ");
    let bullet_width = super::display_width(&bullet_text);
    if width < bullet_width {
        // The width contract covers the bullet too: clip it cell by
        // cell (never splitting a grapheme) instead of emitting it
        // untouched past the budget.
        let mut clipped = String::new();
        let mut used = 0usize;
        for grapheme in bullet_text.graphemes(true) {
            let cells = super::grapheme_width(grapheme);
            if used + cells > width {
                break;
            }
            clipped.push_str(grapheme);
            used += cells;
        }
        if clipped.is_empty() {
            return Vec::new();
        }
        return vec![Span::styled(clipped, dot_style(child.status).0)];
    }
    let bullet = Span::styled(bullet_text, dot_style(child.status).0);
    // Edits with a diff keep the Write/Update title.
    if let Some(diff) = child.diffs.first() {
        if ToolCategory::from(child.kind) == ToolCategory::Edit {
            let verb = if child.name == "write" {
                "Write"
            } else {
                "Update"
            };
            let path = diff.path.clone().unwrap_or_else(|| {
                let label = child.label.lines().next().unwrap_or_default();
                label
                    .split_once(' ')
                    .map_or(label, |(_, argument)| argument)
                    .split("  ")
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            });
            let title = format!("{verb}({})", super::sanitize(&path));
            let fitted = super::clip(&title, width.saturating_sub(bullet_width));
            return vec![
                bullet,
                Span::styled(
                    fitted,
                    Style::default()
                        .fg(theme::TEXT_STRONG)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
        }
    }
    let label = super::sanitize(child.label.lines().next().unwrap_or_default());
    let (name, args, counts) = split_label(&label);
    let text_style = Style::default().fg(theme::TEXT);
    let mut spans = vec![
        bullet,
        Span::styled(
            super::clip(name, width.saturating_sub(bullet_width)),
            Style::default()
                .fg(theme::TEXT_STRONG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let base =
        bullet_width + super::display_width(&super::clip(name, width.saturating_sub(bullet_width)));
    if let Some(args) = args {
        let suffix = counts.map_or(0, |c| 2 + super::display_width(c));
        let after_name = width.saturating_sub(base);
        if after_name > 2 + suffix {
            let budget = after_name - 2 - suffix;
            spans.push(Span::styled("(", text_style));
            spans.push(Span::styled(super::clip(args, budget), text_style));
            spans.push(Span::styled(")", text_style));
            if let Some(counts) = counts {
                spans.push(Span::styled(
                    format!("  {counts}"),
                    Style::default().fg(theme::DIM),
                ));
            }
        } else if after_name > 2 {
            // No room for the counts suffix: keep balanced parens around a
            // clipped argument and drop the counts.
            let budget = after_name - 2;
            spans.push(Span::styled("(", text_style));
            spans.push(Span::styled(super::clip(args, budget), text_style));
            spans.push(Span::styled(")", text_style));
        } else if after_name == 2 {
            spans.push(Span::styled("()", text_style));
        }
    } else if let Some(counts) = counts {
        let room = width.saturating_sub(base);
        if room > 2 {
            spans.push(Span::styled(
                super::clip(&format!("  {counts}"), room),
                Style::default().fg(theme::DIM),
            ));
        }
    }
    spans
}
fn tool_block(lines: &mut Vec<LayoutLine>, child: &ToolChild, context: &Context<'_>) {
    if context.mode == Mode::Compact
        && child.diffs.len() > 1
        && child.status != ItemStatus::Failed
        && ToolCategory::from(child.kind) == ToolCategory::Edit
    {
        edits_block(lines, &[child], context);
        return;
    }
    blank(lines);
    push_title(lines, child, context, "");
    if child.status == ItemStatus::Running {
        shell_tail_lines(lines, child, context);
    }
    if child.status == ItemStatus::Completed && is_delegate(child) {
        push(
            lines,
            super::clip("  ⎿  Done", context.width),
            Style::default().fg(theme::DIM),
            None,
        );
    }
    let open = context.mode == Mode::Detailed
        || context.tools.contains(&child.id)
        || child.status == ItemStatus::Failed;
    tool_body(lines, child, context, open, "");
}

/// The `ToolView` body: failure tail, edit diff, or opened output.
fn tool_body(
    lines: &mut Vec<LayoutLine>,
    child: &ToolChild,
    context: &Context<'_>,
    open: bool,
    prefix: &str,
) {
    // A typed todo list paints checklist rows; the list is read from the
    // call's input, not its output text, so the body preview would only
    // repeat it. A failed call keeps its error body below the checklist.
    if let Some(todos) = child.todos.as_deref() {
        crate::todo::todo_checklist(lines, context.width, todos);
        if child.status != ItemStatus::Failed {
            return;
        }
    }
    let user_expanded = context.tools.contains(&child.id);
    let output_rows = if user_expanded {
        EXPANDED_ROWS
    } else if context.mode == Mode::Detailed {
        DETAILED_OUTPUT_ROWS
    } else {
        COMPACT_OUTPUT_ROWS
    };
    // Preview sanitizes only the lines it actually shows.
    if child.status == ItemStatus::Failed {
        if !child.body.trim().is_empty() {
            preview(
                lines,
                &child.body,
                output_rows,
                true,
                theme::ERROR,
                context.width,
                context.mode,
            );
        }
    } else if !child.diffs.is_empty() && ToolCategory::from(child.kind) == ToolCategory::Edit {
        // One card per changed file. The row header already titles the
        // first card; every later file gets its own title line first.
        for (index, diff) in child.diffs.iter().enumerate() {
            if index > 0 {
                blank(lines);
                let single = ToolChild {
                    mcp_server: None,
                    diffs: vec![diff.clone()],
                    ..child.clone()
                };
                push_title(lines, &single, context, prefix);
            }
            diff_body(lines, child, diff, context);
        }
    } else if open && !child.body.trim().is_empty() {
        preview(
            lines,
            &child.body,
            output_rows,
            false,
            theme::DIM,
            context.width,
            context.mode,
        );
    }
    if child.truncated {
        push(
            lines,
            super::clip(
                "  ⎿  output truncated by the server; the full text is not available here",
                context.width,
            ),
            Style::default().fg(theme::WARNING),
            None,
        );
    }
}

/// `  ⎿  first` then five-space continuation rows. Compact previews three
/// lines (four when exactly one would be hidden, with no note); failures keep
/// the tail with the note above the shown lines.
fn preview(
    lines: &mut Vec<LayoutLine>,
    text: &str,
    budget: usize,
    tail: bool,
    color: ratatui::style::Color,
    width: usize,
    mode: Mode,
) {
    // Count and slice straight from the line iterator: collecting one
    // entry per body line made preview cost grow with the body instead
    // of the handful of lines actually shown.
    let trimmed = text.trim_end();
    let total = trimmed.lines().count();
    let show = if total.saturating_sub(budget) == 1 {
        budget + 1
    } else {
        budget
    };
    let shown_hidden = total.saturating_sub(show);
    let style = Style::default().fg(color);
    let note = if tail {
        (shown_hidden > 0).then(|| format!("     … +{shown_hidden} earlier lines"))
    } else if shown_hidden > 1 {
        Some(match mode {
            Mode::Compact => format!("     … +{shown_hidden} lines (ctrl+o to expand)"),
            Mode::Detailed => format!("     … +{shown_hidden} lines"),
        })
    } else {
        None
    };
    if tail {
        if let Some(note) = &note {
            push(lines, super::clip(note, width), style, None);
        }
    }
    let shown = trimmed
        .lines()
        .skip(if tail { shown_hidden } else { 0 })
        .take(if tail { usize::MAX } else { show });
    for (index, line) in shown.enumerate() {
        let gutter = if index == 0 { "  ⎿  " } else { "     " };
        push(
            lines,
            super::clip(&format!("{gutter}{}", super::sanitize(line)), width),
            style,
            None,
        );
    }
    if !tail {
        if let Some(note) = &note {
            push(lines, super::clip(note, width), style, None);
        }
    }
}

fn noun(count: usize) -> &'static str {
    if count == 1 {
        "line"
    } else {
        "lines"
    }
}

/// `⎿  Added N lines, removed M lines`, then the clamped diff.
fn diff_body(
    lines: &mut Vec<LayoutLine>,
    child: &ToolChild,
    diff: &DiffPreview,
    context: &Context<'_>,
) {
    {
        let bold = Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(theme::DIM);
        // "  ⎿  Added N lines, removed M lines" with the numbers bold,
        // fitted cumulatively so no span paints past the row width.
        let spans = vec![
            Span::styled("  ⎿  Added ", dim),
            Span::styled(diff.additions.to_string(), bold),
            Span::styled(
                if diff.additions == 1 {
                    " line, removed ".to_owned()
                } else {
                    " lines, removed ".to_owned()
                },
                dim,
            ),
            Span::styled(diff.deletions.to_string(), bold),
            Span::styled(
                if diff.deletions == 1 {
                    " line".to_owned()
                } else {
                    " lines".to_owned()
                },
                dim,
            ),
        ];
        push_spans(lines, super::fit_spans(spans, context.width), None);
    }
    diff_rows(lines, child, diff, context);
}

/// The changed lines of one file, clamped to the row budget. A clamped
/// preview colours the text only; an opened diff paints full-width
/// add/remove backgrounds like the reference `<diff>` element.
fn diff_rows(
    lines: &mut Vec<LayoutLine>,
    child: &ToolChild,
    diff: &DiffPreview,
    context: &Context<'_>,
) {
    let user_expanded = context.tools.contains(&child.id);
    let budget = if user_expanded {
        EXPANDED_ROWS
    } else if context.mode == Mode::Detailed {
        DETAILED_DIFF_ROWS
    } else {
        COMPACT_DIFF_ROWS
    };
    let gutter_digits = if diff.numbered {
        diff.lines
            .iter()
            .filter_map(|line| line.new_line.or(line.old_line))
            .max()
            .map_or(0, |max| max.to_string().len())
    } else {
        0
    };
    let width = context.width;
    // Hidden count is computed directly: every non-header source line
    // minus the non-header source lines actually painted, plus the
    // server-hidden lines the preview never carried.
    let total_non_header = diff
        .lines
        .iter()
        .filter(|line| line.kind != DiffLineKind::Header)
        .count();
    let mut painted_source = 0usize;
    let mut painted_rows = 0usize;
    let mut header_seen = false;
    // Word highlights are computed lazily, only for remove/add pairs that
    // reach the screen within the row budget.
    let mut pair_cache: WordPairCache = std::collections::HashMap::new();
    for (index, line) in diff.lines.iter().enumerate() {
        let raw = line.text.as_str();
        // Header lines: skip ---/+++ and the first @@; later @@ paints "   ..."
        if line.kind == DiffLineKind::Header {
            if raw.starts_with("---") || raw.starts_with("+++") {
                continue;
            }
            if raw.starts_with("@@") {
                if header_seen {
                    if painted_rows < budget {
                        push(
                            lines,
                            super::clip("   ...", width),
                            Style::default().fg(theme::DIM),
                            None,
                        );
                        painted_rows += 1;
                    }
                } else {
                    header_seen = true;
                }
                continue;
            }
            continue;
        }
        if painted_rows >= budget {
            break;
        }
        let text_owned = painted_text(line);
        let ranges = if matches!(line.kind, DiffLineKind::Add | DiffLineKind::Remove) {
            word_ranges_for_line(&diff.lines, index, &mut pair_cache)
        } else {
            Vec::new()
        };
        let row = margarita_ui::diff_view::DiffRow {
            kind: line.kind,
            text: &text_owned,
            old_line: line.old_line,
            new_line: line.new_line,
            word_ranges: &ranges,
        };
        let painted = margarita_ui::diff_view::paint(&row, gutter_digits, width);
        let painted_len = painted.len();
        let take = painted_len.min(budget - painted_rows);
        for pl in painted.into_iter().take(take) {
            let start = lines.len();
            lines.push(LayoutLine {
                spans: pl
                    .spans
                    .into_iter()
                    .map(|span| Span::styled(span.content.into_owned(), span.style))
                    .collect(),
                start,
                hit: None,
                live: None,
            });
            painted_rows += 1;
        }
        // A source line counts as painted only when every wrapped row
        // of it was taken; a partly shown line is still hidden in part.
        if take == painted_len && take > 0 {
            painted_source += 1;
        }
    }
    let hidden = total_non_header
        .saturating_sub(painted_source)
        .saturating_add(diff.hidden);
    if hidden > 0 {
        let (text, hit) = if context.mode == Mode::Detailed || user_expanded {
            (
                format!(
                    "    … {hidden} more {} · inspect to read the rest",
                    noun(hidden)
                ),
                None,
            )
        } else {
            (
                format!("    … {hidden} more {} · Enter to expand", noun(hidden)),
                Some(Hit::Tool(child.id.clone())),
            )
        };
        push(
            lines,
            super::clip(&text, context.width),
            Style::default().fg(theme::DIM),
            hit,
        );
    }
}

type WordPairCache =
    std::collections::HashMap<usize, (Vec<std::ops::Range<usize>>, Vec<std::ops::Range<usize>>)>;

/// The exact string the diff painter paints for one source line: the
/// sanitized text with its marker (and the one separator space after an
/// add/remove marker) removed. Word ranges are computed on this string,
/// so they land on the painted bytes.
fn painted_text(line: &projection::DiffLine) -> String {
    let text_full = super::sanitize(&line.text);
    match line.kind {
        DiffLineKind::Add | DiffLineKind::Remove => text_full
            .strip_prefix(['+', '-'])
            .map_or(text_full.as_str(), |rest| {
                rest.strip_prefix(' ').unwrap_or(rest)
            })
            .to_owned(),
        DiffLineKind::Context => text_full
            .strip_prefix(' ')
            .unwrap_or(text_full.as_str())
            .to_owned(),
        DiffLineKind::Header => text_full,
    }
}

/// Ranges for one painted remove/add line, computed once per pair and only
/// when that pair is actually painted. The cache is keyed by the remove
/// line's index; ranges are byte ranges into `painted_text` for each line.
fn word_ranges_for_line(
    lines: &[projection::DiffLine],
    index: usize,
    cache: &mut WordPairCache,
) -> Vec<std::ops::Range<usize>> {
    // Locate the equal-length remove run and add run this line belongs to.
    let (rem_start, rem_end, adds_start, adds_end, offset) = match lines[index].kind {
        DiffLineKind::Remove => {
            let mut start = index;
            while start > 0 && lines[start - 1].kind == DiffLineKind::Remove {
                start -= 1;
            }
            let mut end = index + 1;
            while end < lines.len() && lines[end].kind == DiffLineKind::Remove {
                end += 1;
            }
            let mut add_end = end;
            while add_end < lines.len() && lines[add_end].kind == DiffLineKind::Add {
                add_end += 1;
            }
            (start, end, end, add_end, index - start)
        }
        DiffLineKind::Add => {
            let mut start = index;
            while start > 0 && lines[start - 1].kind == DiffLineKind::Add {
                start -= 1;
            }
            let mut rem_start = start;
            while rem_start > 0 && lines[rem_start - 1].kind == DiffLineKind::Remove {
                rem_start -= 1;
            }
            let mut add_end = index + 1;
            while add_end < lines.len() && lines[add_end].kind == DiffLineKind::Add {
                add_end += 1;
            }
            (rem_start, start, start, add_end, index - start)
        }
        _ => return Vec::new(),
    };
    if rem_end - rem_start != adds_end - adds_start || rem_end == rem_start {
        return Vec::new();
    }
    let partner_rem = rem_start + offset;
    cache.entry(partner_rem).or_insert_with(|| {
        let old_text = painted_text(&lines[partner_rem]);
        let new_text = painted_text(&lines[adds_start + offset]);
        pair_word_ranges(&old_text, &new_text)
    });
    cache.get(&partner_rem).map_or_else(Vec::new, |(rem, add)| {
        if lines[index].kind == DiffLineKind::Remove {
            rem.clone()
        } else {
            add.clone()
        }
    })
}
fn pair_word_ranges(
    old: &str,
    new: &str,
) -> (Vec<std::ops::Range<usize>>, Vec<std::ops::Range<usize>>) {
    const LCS_CAP: usize = 40_000;
    let old_words: Vec<(usize, &str)> = old.split_word_bound_indices().collect();
    let new_words: Vec<(usize, &str)> = new.split_word_bound_indices().collect();
    let (n, m) = (old_words.len(), new_words.len());
    let mut old_keep = vec![false; n];
    let mut new_keep = vec![false; m];
    // LCS over words, capped: past the cap, common prefix/suffix words are
    // kept and everything between them counts as changed, which keeps the
    // 40% rule honest without quadratic work on huge lines.
    if n.saturating_mul(m) > LCS_CAP {
        let mut prefix = 0usize;
        while prefix < n.min(m) && old_words[prefix].1 == new_words[prefix].1 {
            prefix += 1;
        }
        let mut suffix = 0usize;
        while suffix < n.min(m) - prefix
            && old_words[n - 1 - suffix].1 == new_words[m - 1 - suffix].1
        {
            suffix += 1;
        }
        for keep in old_keep.iter_mut().take(prefix) {
            *keep = true;
        }
        for keep in old_keep.iter_mut().skip(n - suffix) {
            *keep = true;
        }
        for keep in new_keep.iter_mut().take(prefix) {
            *keep = true;
        }
        for keep in new_keep.iter_mut().skip(m - suffix) {
            *keep = true;
        }
    } else {
        let mut dp = vec![vec![0usize; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i][j] = if old_words[i].1 == new_words[j].1 {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < n && j < m {
            if old_words[i].1 == new_words[j].1 {
                old_keep[i] = true;
                new_keep[j] = true;
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    let changed_bytes: usize = old_words
        .iter()
        .zip(&old_keep)
        .filter(|(_, keep)| !**keep)
        .map(|((_, word), _)| word.len())
        .sum::<usize>()
        + new_words
            .iter()
            .zip(&new_keep)
            .filter(|(_, keep)| !**keep)
            .map(|((_, word), _)| word.len())
            .sum::<usize>();
    let combined = old.len() + new.len();
    if combined == 0 || (changed_bytes as f64) > 0.4 * combined as f64 {
        return (Vec::new(), Vec::new());
    }
    let old_ranges: Vec<std::ops::Range<usize>> = old_words
        .iter()
        .zip(&old_keep)
        .filter(|(_, keep)| !**keep)
        .map(|((offset, word), _)| *offset..*offset + word.len())
        .collect();
    let new_ranges: Vec<std::ops::Range<usize>> = new_words
        .iter()
        .zip(&new_keep)
        .filter(|(_, keep)| !**keep)
        .map(|((offset, word), _)| *offset..*offset + word.len())
        .collect();
    (old_ranges, new_ranges)
}
/// Whether the tool body is shown in full or collapsed to its preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expansion {
    Expanded,
    Collapsed,
}

/// The reference shell node: `! command`, `  └ status (exit N)`, then output.
#[must_use]
pub(super) fn shell(
    row: &PresentationRow,
    exit_code: Option<i32>,
    full_body: Option<&str>,
    context: &Context<'_>,
    row_hit: Hit,
    expanded: Expansion,
) -> Vec<LayoutLine> {
    let expanded = expanded == crate::blocks::Expansion::Expanded;
    let mut lines = Vec::new();
    blank(&mut lines);
    push_spans(
        &mut lines,
        vec![
            Span::styled("!", Style::default().fg(theme::SHELL)),
            Span::raw(" "),
            Span::styled(
                super::clip(
                    &super::sanitize(&row.heading),
                    context.width.saturating_sub(3),
                ),
                Style::default().fg(theme::TEXT).bg(theme::SHELL_BG),
            ),
            Span::styled(" ", Style::default().bg(theme::SHELL_BG)),
        ],
        Some(row_hit.clone()),
    );
    let status = match row.status {
        ItemStatus::Running if row.shell_waiting => "running · waiting for output",
        other => status_label(other),
    };
    let exit = exit_code.map_or_else(String::new, |code| format!(" (exit {code})"));
    let failed = exit_code.is_some_and(|code| code != 0) || row.status == ItemStatus::Failed;
    let size_text = context
        .shell_size
        .map_or_else(String::new, |size| format!(" · {}", format_size(size)));
    push(
        &mut lines,
        super::clip(&format!("  ⎿  {status}{exit}{size_text}"), context.width),
        Style::default().fg(if failed { theme::ERROR } else { theme::DIM }),
        Some(row_hit),
    );
    let budget = if expanded {
        EXPANDED_ROWS
    } else if context.mode == Mode::Detailed {
        DETAILED_SHELL_ROWS
    } else {
        COMPACT_SHELL_ROWS
    };
    // The retained canonical body is the evidence; core's three-line live
    // tail is only the fallback when nothing has been retained yet. Only
    // the budgeted lines are sanitized and collected; the hidden count
    // walks raw line boundaries.
    let dim = Style::default().fg(theme::DIM);
    let running = row.status == ItemStatus::Running;
    let (shown, hidden): (Vec<String>, usize) =
        match full_body.filter(|body| !body.trim().is_empty()) {
            Some(body) => {
                let trimmed = body.trim_end();
                let total = trimmed.lines().count();
                let hidden = total.saturating_sub(budget);
                let shown: Vec<String> = if running {
                    let mut tail: Vec<String> = trimmed
                        .lines()
                        .rev()
                        .take(budget)
                        .map(super::sanitize)
                        .collect();
                    tail.reverse();
                    tail
                } else {
                    trimmed.lines().take(budget).map(super::sanitize).collect()
                };
                (shown, hidden)
            }
            None => {
                let tail: Vec<String> = row
                    .shell_tail
                    .iter()
                    .map(|line| super::sanitize(line))
                    .collect();
                let hidden = tail.len().saturating_sub(budget);
                let skip = if running {
                    tail.len().saturating_sub(budget)
                } else {
                    0
                };
                (tail.into_iter().skip(skip).take(budget).collect(), hidden)
            }
        };
    for line in &shown {
        push(
            &mut lines,
            super::clip(&format!("    {line}"), context.width),
            dim,
            None,
        );
    }
    if hidden > 0 {
        let action = if context.mode == Mode::Detailed {
            "inspect"
        } else {
            "Ctrl+O"
        };
        push(
            &mut lines,
            super::clip(
                &format!("    … {hidden} more rows · {action} to read the rest"),
                context.width,
            ),
            dim,
            None,
        );
    }
    if row.shell_truncated {
        push(
            &mut lines,
            super::clip(
                "  ⎿  output truncated by the server; full text not shown",
                context.width,
            ),
            Style::default().fg(theme::WARNING),
            None,
        );
    }
    if context.background_hint && row.status == ItemStatus::Running {
        push(
            &mut lines,
            super::clip("      (ctrl+b to run in background)", context.width),
            dim,
            None,
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use presentation::RowNode;
    use projection::ItemStatus;
    use projection::ToolChild;
    use projection::TranscriptItemId;

    use ratatui::style::Modifier;

    use margarita_ui::theme;

    use super::dot_style;
    use super::pair_word_ranges;
    use super::preview;
    use super::settled_dot;
    use super::split_label;
    use super::status_label;
    use super::title_spans;
    use super::LiveSlot;
    use super::Mode;

    #[test]
    fn timed_out_and_unknown_are_settled_and_never_pulse() {
        // A settled status has a fixed colour and no live slot for paint.
        assert_eq!(settled_dot(ItemStatus::TimedOut), Some(theme::ERROR));
        assert_eq!(settled_dot(ItemStatus::Unknown), Some(theme::DIM));
        assert_eq!(dot_style(ItemStatus::TimedOut).1, None);
        assert_eq!(dot_style(ItemStatus::Unknown).1, None);
        assert_eq!(settled_dot(ItemStatus::Running), None);
        assert_eq!(status_label(ItemStatus::TimedOut), "timed out");
        assert_eq!(status_label(ItemStatus::Unknown), "unknown");
    }

    fn call(id: &str, name: &str) -> ToolChild {
        ToolChild {
            description: None,
            command: None,
            delegate: None,
            mcp_server: None,
            id: TranscriptItemId::from_encoded(id),
            name: name.to_owned(),
            kind: crate::test_support::tool_kind_for_name(name),
            label: String::new(),
            status: ItemStatus::Completed,
            body: String::new(),
            diffs: Vec::new(),
            todos: None,
            has_full_content: false,
            truncated: false,
        }
    }

    #[test]
    fn long_titles_and_summaries_wrap_instead_of_being_cut() {
        let mut shell = call("sh", "bash");
        shell.label = "Shell cargo test --workspace --locked --no-fail-fast".to_owned();
        let kinds = ["read", "grep", "webfetch", "mystery_tool"];
        let calls: Vec<ToolChild> = kinds.iter().map(|name| call(name, name)).collect();
        let group: Vec<&ToolChild> = calls.iter().collect();
        for width in 16..70 {
            for (spans, indent) in [
                (super::title_spans(&shell, 1000, ""), 2),
                (super::summary_spans(&group, false), super::GROUP_INDENT),
            ] {
                let whole: String = spans.iter().map(|span| span.content.as_ref()).collect();
                let lines = crate::text::wrap_spans(spans, width, indent, usize::MAX);
                let texts: Vec<String> = lines
                    .iter()
                    .map(|line| line.iter().map(|span| span.content.as_ref()).collect())
                    .collect();
                for text in &texts {
                    assert!(crate::display_width(text) <= width, "{width}: {text:?}");
                }
                let squash = |text: &str| text.split_whitespace().collect::<String>();
                assert_eq!(
                    squash(&texts.concat()),
                    squash(&whole),
                    "{width}: text lost"
                );
            }
        }
        let lines = crate::text::wrap_spans(super::title_spans(&shell, 1000, ""), 24, 2, 2);
        assert_eq!(lines.len(), 2, "a capped title stops at its limit");
        assert!(lines[1].iter().any(|span| span.content.ends_with('…')));
    }

    #[test]
    fn shells_and_reads_share_one_entry_and_edits_do_not() {
        let calls = [
            call("a", "bash"),
            call("b", "read"),
            call("c", "bash"),
            call("d", "edit"),
            call("e", "bash"),
        ];
        let nodes = presentation::row_nodes(&calls, presentation::CallDetail::Grouped);
        assert_eq!(
            nodes,
            [RowNode::Group(0..3), RowNode::Call(3), RowNode::Group(4..5)]
        );
        let group: Vec<&ToolChild> = calls[..3].iter().collect();
        let summary_text: String = super::summary_spans(&group, false)
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(summary_text.trim(), "Ran 2 shell commands, read 1 file");
    }

    #[test]
    fn split_label_handles_every_prefix_and_odd_input() {
        for prefix in [
            "Read", "Search", "Edit", "Shell", "Code", "Fetch", "Delegate", "glob",
        ] {
            let label = format!("{prefix} subject here");
            assert_eq!(split_label(&label), (prefix, Some("subject here"), None));
        }
        assert_eq!(
            split_label("Edit src/a.rs  +3 -1"),
            ("Edit", Some("src/a.rs"), Some("+3 -1"))
        );
        assert_eq!(split_label("glob"), ("glob", None, None));
        assert_eq!(split_label(""), ("", None, None));
        assert_eq!(split_label("   "), ("", None, None));
        assert_eq!(
            split_label("Read a\nsecond line"),
            ("Read", Some("a"), None)
        );
        assert_eq!(
            split_label("Fetch https://exämple.invalid/päth"),
            ("Fetch", Some("https://exämple.invalid/päth"), None)
        );
        // A single space is not a counts separator.
        assert_eq!(split_label("Edit a.rs +3"), ("Edit", Some("a.rs +3"), None));
    }

    #[test]
    fn title_line_spans_carry_status_colours_and_bold_name() {
        let mut done = call("a", "read");
        done.label = "Read a.rs".to_owned();
        done.status = ItemStatus::Completed;
        let spans = title_spans(&done, 80, "");
        assert_eq!(spans[0].content, "● ");
        assert_eq!(spans[0].style.fg, Some(theme::SUCCESS));
        assert_eq!(spans[1].content, "Read");
        assert_eq!(spans[1].style.fg, Some(theme::TEXT_STRONG));
        assert!(spans[1].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[2].content, "(");
        assert_eq!(spans[3].content, "a.rs");
        assert_eq!(spans[3].style.fg, Some(theme::TEXT));
        let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, "● Read(a.rs)");
        // Failed dot is ERROR; running under reduced motion is DIM.
        let mut failed = done.clone();
        failed.status = ItemStatus::Failed;
        assert_eq!(title_spans(&failed, 80, "")[0].style.fg, Some(theme::ERROR));
        // A pulsing dot leaves its colour to paint: layout sets no fg and
        // hands back the live slot instead.
        let mut running = done;
        running.status = ItemStatus::Running;
        assert_eq!(title_spans(&running, 80, "")[0].style.fg, None);
        assert_eq!(
            dot_style(running.status).1,
            Some(LiveSlot::Dot(ItemStatus::Running))
        );
        // Counts ride after the arguments in DIM.
        let mut counted = call("c", "edit");
        counted.label = "Edit src/a.rs  +3 -1".to_owned();
        let spans = title_spans(&counted, 80, "");
        let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, "● Edit(src/a.rs)  +3 -1");
        assert_eq!(spans.last().expect("counts").content, "  +3 -1");
    }

    #[test]
    fn title_line_fits_forty_columns_without_overflow() {
        let mut child = call("a", "bash");
        child.label = format!("Shell {}", "x".repeat(200));
        child.status = ItemStatus::Running;
        let spans = title_spans(&child, 40, "");
        let width: usize = spans
            .iter()
            .map(|span| unicode_width::UnicodeWidthStr::width(span.content.as_ref()))
            .sum();
        assert!(width <= 40, "title fits: {width}");
    }
    fn preview_lines(text: &str, budget: usize, tail: bool, mode: Mode) -> Vec<String> {
        let mut lines = Vec::new();
        preview(&mut lines, text, budget, tail, theme::DIM, 80, mode);
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn diff_hidden_count_includes_partly_painted_lines() {
        use projection::DiffLine;
        use projection::DiffLineKind;
        use std::collections::HashMap;
        let child = call("c1", "edit");
        let long = "x".repeat(200);
        let mut diff_lines: Vec<DiffLine> = vec![
            DiffLine {
                kind: DiffLineKind::Header,
                text: "--- a/f".to_owned(),
                old_line: None,
                new_line: None,
            },
            DiffLine {
                kind: DiffLineKind::Header,
                text: "+++ b/f".to_owned(),
                old_line: None,
                new_line: None,
            },
            DiffLine {
                kind: DiffLineKind::Header,
                text: "@@ -0,0 +1,4 @@".to_owned(),
                old_line: None,
                new_line: None,
            },
        ];
        for index in 0..4 {
            diff_lines.push(DiffLine {
                kind: DiffLineKind::Add,
                text: format!("+{long}"),
                old_line: None,
                new_line: Some(index + 1),
            });
        }
        let diff = projection::DiffPreview {
            path: Some("f".to_owned()),
            lines: diff_lines,
            additions: 4,
            deletions: 0,
            hidden: 0,
            numbered: false,
        };
        let groups: std::collections::BTreeSet<TranscriptItemId> =
            std::collections::BTreeSet::new();
        let tools: std::collections::BTreeSet<TranscriptItemId> = std::collections::BTreeSet::new();
        let child_pages: std::collections::BTreeMap<TranscriptItemId, usize> =
            std::collections::BTreeMap::new();
        let running_seen: HashMap<TranscriptItemId, std::time::Instant> = HashMap::new();
        let context = super::Context {
            working: false,
            width: 20,
            mode: Mode::Compact,
            groups: &groups,
            tools: &tools,
            child_pages: &child_pages,
            background_hint: false,
            running_seen: &running_seen,
            shell_size: None,
        };
        let mut lines = Vec::new();
        super::diff_body(&mut lines, &child, &diff, &context);
        let text: String = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("… 3 more lines"),
            "partly painted line counts as hidden: {text}"
        );
    }

    #[test]
    fn compact_preview_shows_three_lines_then_the_note() {
        let body = (1..=8)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let got = preview_lines(&body, 3, false, Mode::Compact);
        assert_eq!(got[0], "  ⎿  row 1");
        assert_eq!(got[1], "     row 2");
        assert_eq!(got[2], "     row 3");
        assert_eq!(got[3], "     … +5 lines (ctrl+o to expand)");
        assert_eq!(got.len(), 4);
    }

    #[test]
    fn compact_preview_with_one_hidden_line_shows_four_and_no_note() {
        let body = (1..=4)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let got = preview_lines(&body, 3, false, Mode::Compact);
        assert_eq!(got.len(), 4);
        assert!(got.iter().all(|line| !line.contains("… +")), "{got:?}");
        assert_eq!(got[3], "     row 4");
    }

    #[test]
    fn detailed_preview_note_omits_the_expand_hint() {
        let body = (1..=8)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let got = preview_lines(&body, 3, false, Mode::Detailed);
        assert_eq!(got.last().expect("note"), "     … +5 lines");
    }

    #[test]
    fn failure_preview_keeps_the_tail_with_the_note_above() {
        let body = (1..=8)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let got = preview_lines(&body, 3, true, Mode::Compact);
        assert_eq!(got[0], "     … +5 earlier lines");
        assert_eq!(got[1], "  ⎿  row 6");
        assert_eq!(got[3], "     row 8");
    }
    #[test]
    fn running_group_uses_present_tense_with_bold_counts() {
        let mut read_a = call("ra", "read");
        read_a.status = ItemStatus::Running;
        let calls = [read_a, call("rb", "read"), call("gc", "grep")];
        let spans = super::summary_spans(&calls.iter().collect::<Vec<_>>(), true);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "   Reading 2 files, searching for 1 pattern…");
        let bold: Vec<String> = spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::BOLD))
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(bold, vec!["2".to_owned(), "1".to_owned()]);
        let lowered = spans.iter().find(|span| span.content.contains("searching"));
        assert!(lowered.is_some(), "later verbs are lowercased");
        let done_text: String = super::summary_spans(&calls.iter().collect::<Vec<_>>(), false)
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            done_text.trim(),
            "Read 2 files, searched for 1 pattern",
            "the done-tense summary stays available to callers that need plain text"
        );
    }
    #[test]
    fn word_pair_marks_changed_words_under_forty_percent() {
        let (old, new) = pair_word_ranges("the quick brown fox", "the quick red fox");
        assert_eq!(
            old.iter()
                .map(|r| "the quick brown fox"[r.clone()].to_owned())
                .collect::<Vec<_>>(),
            vec!["brown"]
        );
        assert_eq!(
            new.iter()
                .map(|r| "the quick red fox"[r.clone()].to_owned())
                .collect::<Vec<_>>(),
            vec!["red"]
        );
    }

    #[test]
    fn word_pair_over_forty_percent_marks_nothing() {
        let (old, new) = pair_word_ranges("alpha beta gamma delta", "one two three four");
        assert!(old.is_empty() && new.is_empty());
    }

    #[test]
    fn word_pair_over_two_hundred_words_is_skipped() {
        // Mostly-equal lines whose common words sit in the middle: the
        // LCS cap path keeps only the common prefix/suffix (here none),
        // so everything counts as changed and the 40% rule empties the
        // result. True LCS would keep the shared middle and return
        // ranges, so an empty result here can only come from the cap.
        let common: Vec<String> = (0..141).map(|i| format!("c{i}")).collect();
        let old_parts: Vec<String> = (0..30)
            .map(|i| format!("o{i}"))
            .chain(common.iter().cloned())
            .chain((0..30).map(|i| format!("t{i}")))
            .collect();
        let new_parts: Vec<String> = (0..30)
            .map(|i| format!("n{i}"))
            .chain(common.iter().cloned())
            .chain((0..30).map(|i| format!("u{i}")))
            .collect();
        let old = format!("{} ", old_parts.join(" "));
        let new = format!("{} ", new_parts.join(" "));
        let (o, n) = pair_word_ranges(&old, &new);
        assert!(
            o.is_empty() && n.is_empty(),
            "cap path over 200 words reports nothing: {o:?} {n:?}"
        );
        // The cap path still marks a single changed middle word in an
        // otherwise equal over-cap pair, via its prefix/suffix trim.
        let mut changed = old_parts.clone();
        changed[100] = "changed".to_owned();
        let changed = format!("{} ", changed.join(" "));
        let (o, n) = pair_word_ranges(&old, &changed);
        assert_eq!(
            o.iter()
                .map(|r| old[r.clone()].to_owned())
                .collect::<Vec<_>>(),
            vec!["c70".to_owned()],
            "the one changed word is marked through the cap path"
        );
        assert_eq!(
            n.iter()
                .map(|r| changed[r.clone()].to_owned())
                .collect::<Vec<_>>(),
            vec!["changed".to_owned()]
        );
    }
    #[test]
    fn word_ranges_land_on_the_painted_multibyte_text() {
        use projection::DiffLine;
        use projection::DiffLineKind;
        let old = DiffLine {
            kind: DiffLineKind::Remove,
            text: "-café au lait ☕".to_owned(),
            old_line: Some(1),
            new_line: None,
        };
        let new = DiffLine {
            kind: DiffLineKind::Add,
            text: "+café du lait ☕".to_owned(),
            old_line: None,
            new_line: Some(1),
        };
        let old_painted = super::painted_text(&old);
        let new_painted = super::painted_text(&new);
        assert_eq!(old_painted, "café au lait ☕");
        assert_eq!(new_painted, "café du lait ☕");
        let (old_ranges, new_ranges) = pair_word_ranges(&old_painted, &new_painted);
        assert_eq!(
            old_ranges
                .iter()
                .map(|range| old_painted[range.clone()].to_owned())
                .collect::<Vec<_>>(),
            vec!["au"]
        );
        assert_eq!(
            new_ranges
                .iter()
                .map(|range| new_painted[range.clone()].to_owned())
                .collect::<Vec<_>>(),
            vec!["du"]
        );
    }

    #[test]
    fn title_bullet_alone_fits_below_its_own_width() {
        let mut child = call("n", "read");
        child.label = "Read a.rs".to_owned();
        for prefix in ["", "   "] {
            for width in 0..8usize {
                let spans = title_spans(&child, width, prefix);
                let total: usize = spans
                    .iter()
                    .map(|span| super::super::display_width(span.content.as_ref()))
                    .sum();
                assert!(
                    total <= width,
                    "prefix {prefix:?} width {width}: total {total} for {spans:?}"
                );
            }
        }
        // A one-cell budget with no prefix keeps the bullet glyph itself.
        let spans = title_spans(&child, 1, "");
        assert_eq!(spans.len(), 1, "{spans:?}");
        assert_eq!(spans[0].content, "●");
    }

    #[test]
    fn title_at_narrow_width_reserves_suffix_or_drops_it() {
        let mut child = call("n", "edit");
        child.label = format!("Edit {}  +12 -3", "x".repeat(80));
        child.status = ItemStatus::Completed;
        for width in [12usize, 18, 24, 40] {
            let spans = title_spans(&child, width, "");
            let total: usize = spans
                .iter()
                .map(|span| super::super::display_width(span.content.as_ref()))
                .sum();
            assert!(total <= width, "width {width}: total {total} for {spans:?}");
        }
        let spans = title_spans(&child, 40, "");
        let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            joined.contains("+12 -3"),
            "suffix kept when it fits: {joined}"
        );
        assert!(
            joined.contains(")  +12 -3"),
            "paren closes before the counts: {joined}"
        );
    }

    fn expanded_group_text(
        children: &[ToolChild],
        child_page: Option<usize>,
        open: &[usize],
    ) -> String {
        use std::collections::BTreeMap;
        use std::collections::BTreeSet;
        use std::collections::HashMap;

        let groups: BTreeSet<TranscriptItemId> =
            [children.first().expect("group children").id.clone()]
                .into_iter()
                .collect();
        let tools: BTreeSet<TranscriptItemId> = open
            .iter()
            .map(|index| children[*index].id.clone())
            .collect();
        let mut child_pages: BTreeMap<TranscriptItemId, usize> = BTreeMap::new();
        if let Some(page) = child_page {
            child_pages.insert(children.first().expect("group children").id.clone(), page);
        }
        let running_seen: HashMap<TranscriptItemId, std::time::Instant> = HashMap::new();
        let context = super::Context {
            working: false,
            width: 80,
            mode: Mode::Compact,
            groups: &groups,
            tools: &tools,
            child_pages: &child_pages,
            background_hint: false,
            running_seen: &running_seen,
            shell_size: None,
        };
        let refs: Vec<&ToolChild> = children.iter().collect();
        let mut lines = Vec::new();
        super::group_block(&mut lines, &refs, false, &context);
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn read_at(index: usize) -> ToolChild {
        let mut child = call(&format!("c{index:02}"), "read");
        child.label = format!("Read file-{index:02}.rs");
        child
    }

    #[test]
    fn nested_children_page_running_first_and_report_true_totals() {
        // No failure branch exists to cover here: the row builder excludes
        // Failed children from a fold segment and `fold` paints them as
        // standalone rows (pinned at view level), so a group page only
        // prioritizes the running call.
        let mut calls: Vec<ToolChild> = (0..27).map(read_at).collect();
        calls[21].status = ItemStatus::Running;

        // Default page: the only running call sits on page 3, so page 3
        // wins over page 0 and the footer reports the true totals.
        let text = expanded_group_text(&calls, None, &[]);
        assert!(
            text.contains("showing 7 of 27 nested calls · page 3/3 · [/] page"),
            "{text}"
        );
        assert!(text.contains("file-21"), "{text}");
        assert!(!text.contains("file-00"), "page 0 stays off page 3: {text}");

        // An explicit page overrides the running-first default.
        let first = expanded_group_text(&calls, Some(0), &[]);
        assert!(
            first.contains("showing 10 of 27 nested calls · page 1/3 · [/] page"),
            "{first}"
        );
        assert!(first.contains("file-00"), "{first}");
        assert!(!first.contains("file-21"), "{first}");

        // A running call on page 2 makes page 2 the default.
        calls[21].status = ItemStatus::Completed;
        calls[12].status = ItemStatus::Running;
        let running = expanded_group_text(&calls, None, &[]);
        assert!(running.contains("page 2/3"), "{running}");
        assert!(running.contains("file-12"), "{running}");

        // A single page with nothing omitted suppresses the footer.
        let few: Vec<ToolChild> = (0..3).map(read_at).collect();
        let single = expanded_group_text(&few, None, &[]);
        assert!(single.contains("file-00"), "{single}");
        assert!(!single.contains("showing"), "{single}");
        assert!(!single.contains("[/]"), "{single}");
    }

    #[test]
    fn expanded_group_body_budget_keeps_every_title() {
        let calls: Vec<ToolChild> = (0..10)
            .map(|index| {
                let mut child = read_at(index);
                child.status = ItemStatus::Failed;
                child.body = (0..8)
                    .map(|line| format!("err-{index:02}-{line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                child
            })
            .collect();
        let text = expanded_group_text(&calls, None, &[]);
        for index in 0..10 {
            assert!(
                text.contains(&format!("file-{index:02}")),
                "title {index} stays painted: {text}"
            );
        }
        let body_rows = text.lines().filter(|line| line.contains("err-")).count();
        assert!(
            body_rows <= super::GROUP_BODY_ROWS,
            "bodies stop at the aggregate budget: {body_rows} rows in {text}"
        );
        assert!(body_rows > 0, "early bodies still paint: {text}");
        assert!(
            text.contains("+7 bodies omitted (row budget)"),
            "one omission notice counting only fully omitted bodies: {text}"
        );
        assert!(
            text.contains("showing 10 of 10 nested calls"),
            "single-page footer stays when bodies were omitted: {text}"
        );
        assert!(!text.contains("err-09-"), "last body omitted: {text}");
    }

    #[test]
    fn expanded_group_budget_counts_only_fully_omitted_bodies() {
        let mut calls: Vec<ToolChild> = (0..10)
            .map(|index| {
                let mut child = read_at(index);
                child.status = ItemStatus::Failed;
                child.body = (0..8)
                    .map(|line| format!("err-{index:02}-{line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                child
            })
            .collect();
        // Child 1 is user-opened with a 30-row body: only the rows left
        // after child 0 paint, so it is truncated, not omitted.
        calls[1].status = ItemStatus::Completed;
        calls[1].body = (0..30)
            .map(|line| format!("big1-{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = expanded_group_text(&calls, None, &[1]);
        assert!(text.contains("big1-00"), "partial body starts: {text}");
        assert!(
            text.contains("big1-07"),
            "partial body reaches budget: {text}"
        );
        assert!(
            !text.contains("big1-08"),
            "partial body stops at budget: {text}"
        );
        assert!(
            text.contains("+8 bodies omitted (row budget)"),
            "only the fully omitted bodies count: {text}"
        );
        assert!(!text.contains("+9 bodies omitted"), "{text}");
        let body_rows = text
            .lines()
            .filter(|line| line.contains("err-") || line.contains("big1-"))
            .count();
        assert!(
            body_rows <= super::GROUP_BODY_ROWS,
            "aggregate budget holds: {body_rows} in {text}"
        );
    }

    #[test]
    fn expanded_group_signals_a_body_truncated_by_the_budget() {
        // One opened 30-row body in a single-child group: the budget
        // paints the first 12 rows and the cut must be visible even
        // though nothing was fully omitted and no footer prints.
        let mut child = read_at(0);
        child.body = (0..30)
            .map(|line| format!("big-{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = expanded_group_text(&[child], None, &[0]);
        let painted = text.lines().filter(|line| line.contains("big-")).count();
        assert_eq!(
            painted,
            super::GROUP_BODY_ROWS,
            "body stops at the budget: {text}"
        );
        assert!(text.contains("big-00"), "{text}");
        assert!(text.contains("big-11"), "{text}");
        assert!(!text.contains("big-12"), "{text}");
        assert!(
            text.contains("body truncated: 12 of 30 rows shown (row budget)"),
            "truncation is signalled: {text}"
        );
        assert!(!text.contains("bodies omitted"), "{text}");
        assert!(!text.contains("showing"), "no footer on one page: {text}");
    }

    #[test]
    fn a_typed_todo_list_paints_checklist_rows_and_drops_the_body_preview() {
        use std::collections::BTreeMap;
        use std::collections::BTreeSet;
        use std::collections::HashMap;

        let mut child = call("todo", "todowrite");
        child.kind = harness_api::ToolKind::Todo;
        // The raw input body would only repeat the typed list, so a child
        // that carries one never paints it as a body preview.
        child.body = "raw todo input body".to_owned();
        child.todos = Some(vec![
            projection::TodoItem {
                text: "write the parser".to_owned(),
                status: projection::TodoStatus::Completed,
            },
            projection::TodoItem {
                text: "wire the REPL".to_owned(),
                status: projection::TodoStatus::Pending,
            },
        ]);
        let groups: BTreeSet<TranscriptItemId> = BTreeSet::new();
        let tools: BTreeSet<TranscriptItemId> = BTreeSet::new();
        let child_pages: BTreeMap<TranscriptItemId, usize> = BTreeMap::new();
        let running_seen: HashMap<TranscriptItemId, std::time::Instant> = HashMap::new();
        let context = super::Context {
            working: false,
            width: 80,
            mode: Mode::Compact,
            groups: &groups,
            tools: &tools,
            child_pages: &child_pages,
            background_hint: false,
            running_seen: &running_seen,
            shell_size: None,
        };
        let mut lines = Vec::new();
        super::tool_block(&mut lines, &child, &context);
        let text: String = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("[x] write the parser"), "{text}");
        assert!(text.contains("[ ] wire the REPL"), "{text}");
        assert!(
            !text.contains("raw todo input body"),
            "the checklist replaces the body preview: {text}"
        );
    }

    #[test]
    fn a_failed_todo_call_keeps_its_error_body_below_the_checklist() {
        use std::collections::BTreeMap;
        use std::collections::BTreeSet;
        use std::collections::HashMap;

        let mut child = call("todo", "todowrite");
        child.kind = harness_api::ToolKind::Todo;
        child.status = ItemStatus::Failed;
        child.body = "todo write failed".to_owned();
        child.todos = Some(vec![projection::TodoItem {
            text: "write the parser".to_owned(),
            status: projection::TodoStatus::Pending,
        }]);
        let groups: BTreeSet<TranscriptItemId> = BTreeSet::new();
        let tools: BTreeSet<TranscriptItemId> = BTreeSet::new();
        let child_pages: BTreeMap<TranscriptItemId, usize> = BTreeMap::new();
        let running_seen: HashMap<TranscriptItemId, std::time::Instant> = HashMap::new();
        let context = super::Context {
            working: false,
            width: 80,
            mode: Mode::Compact,
            groups: &groups,
            tools: &tools,
            child_pages: &child_pages,
            background_hint: false,
            running_seen: &running_seen,
            shell_size: None,
        };
        let mut lines = Vec::new();
        super::tool_block(&mut lines, &child, &context);
        let text: String = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("[ ] write the parser"), "{text}");
        assert!(
            text.contains("todo write failed"),
            "a failed call keeps its error body: {text}"
        );
    }
}
