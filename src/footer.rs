//! Pure, width-aware footer projection.
//!
//! The footer is exactly one stable row. Every figure here is either reported
//! by the server or an explicit unavailable marker; nothing is derived from
//! transcript length, cached reads, or a guessed model limit. The frontend
//! only chooses colors and binds the returned actions to its own routes.

use harness_api::ModelRef;
use harness_api::Usage;
use harness_api::UsageReport;
use unicode_width::UnicodeWidthStr;

/// Server-backed execution state, plus the one local needs-input condition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExecutionState {
    /// No snapshot yet.
    Connecting,
    /// The server cannot be reached.
    Offline,
    /// The server rejected the credential.
    Unauthorized,
    /// The server supervisor has stopped.
    Disconnected,
    /// The server is too old for this client.
    Incompatible,
    /// The overview route, which has no single session to report.
    Overview,
    /// A turn is running.
    Working,
    /// A retry is in progress.
    Retrying,
    /// No turn is running.
    Idle,
    /// Ready with no session-specific activity to report.
    Connected,
    /// A permission or form is waiting for the reader.
    NeedsInput,
}

impl ExecutionState {
    /// The status word painted in the footer.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Offline => "offline",
            Self::Unauthorized => "unauthorized",
            Self::Disconnected => "disconnected",
            Self::Incompatible => "incompatible server",
            Self::Overview => "overview",
            Self::Working => "working",
            Self::Retrying => "retrying",
            Self::Idle => "idle",
            Self::Connected => "connected",
            Self::NeedsInput => "needs input · F4 review",
        }
    }
}

/// What one visible footer segment means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SegmentRole {
    /// Selected agent identity.
    Agent,
    /// Reported permission policy for the open session.
    Permissions,
    /// Selected model, provider and variant.
    Model,
    /// Backend execution state.
    State,
    /// Lifetime input and output tokens.
    Tokens,
    /// Tightest usage-limit percentage from the last cached report.
    Limit,
    /// Server-reported session spend.
    Cost,
    /// Authoritative queue depth.
    Queue,
    /// Running background shells/agents counts.
    Background,
}

/// A route owned by the frontend and bound to a visible segment only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FooterAction {
    /// Open the agent chooser.
    AgentPicker,
    /// Open the model and variant picker.
    ModelPicker,
    /// Open the authoritative queue disclosure.
    QueueInspect,
    /// Open the background-work overlay.
    Jobs,
    /// Open the detailed status view.
    Status,
    /// Open the bounded authoritative usage popup.
    Usage,
}

/// One painted run of the footer row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FooterSegment {
    /// Display text after width degradation.
    pub text: String,
    /// Semantic meaning, for styling and hit testing.
    pub role: SegmentRole,
    /// Action bound to this segment, when it is visible.
    pub action: Option<FooterAction>,
}

/// All facts needed for one footer projection.
///
/// Lifetimes are borrowed from the authoritative snapshot; the selector never
/// retains a competing copy of server state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FooterFacts<'a> {
    /// Server-reported selected agent.
    pub agent: Option<&'a str>,
    /// Harness-reported permission policy words for the open session,
    /// from the last authoritative policy read. `None` until one lands;
    /// never derived from the agent or guessed.
    pub permissions: Option<&'a str>,
    /// Server-reported selected model, including variant.
    pub model: Option<&'a ModelRef>,
    /// Backend state, or the local needs-input condition.
    pub state: ExecutionState,
    /// Server-authoritative inbox count.
    pub queued: usize,
    /// A turn is running, so Esc interrupts it.
    pub interruptible: bool,
    /// Running shell jobs.
    pub shells: usize,
    /// Running agent (subagent) jobs.
    pub agents: usize,
    /// Whether the harness advertises jobs at all. When it does not,
    /// the counts and their manage action are hidden, not faked.
    pub jobs_supported: bool,
    /// Lifetime input and output tokens, borrowed from the server snapshot.
    /// `None` until the server reports them; never derived from transcript
    /// length or shown as zero.
    pub tokens: Option<&'a Usage>,
    /// Tightest usage-limit percentage from the last cached report. `None`
    /// until `/usage` has been opened and a report lands; the footer never
    /// fetches it proactively and never fabricates it.
    ///
    /// The context-window figure (`ctx`) is deliberately absent here: the
    /// shell has no read path that pairs context tokens and limit with these
    /// footer facts, and wiring one up is a separate scoped task, so this row
    /// shows neither.
    pub usage_percent: Option<f64>,
    /// Lifetime server-reported cost in US dollars.
    pub cost: Option<f64>,
    /// Whether the underlying figures may be out of date.
    pub stale: bool,
}

#[derive(Clone, Debug)]
struct Candidate {
    segment: FooterSegment,
    priority: u8,
    min_width: u16,
}

const SEPARATOR: &str = " · ";

/// Projects footer facts into the segments that fit `width`.
///
/// At ordinary widths every available figure is shown. Narrow widths drop
/// detail in a fixed priority order: the state and an actionable queue survive
/// first, then agent, tokens and spend, then the model. No segment is painted
/// outside the row and no unavailable figure is rendered as zero.
#[must_use]
pub(crate) fn footer_segments(facts: &FooterFacts<'_>, width: u16) -> Vec<FooterSegment> {
    let mut candidates = Vec::new();
    if let Some(agent) = facts.agent {
        let name =
            margarita_ui::ui::truncate_end(&crate::app::draw::safe_text(agent), usize::from(width));
        if !name.is_empty() {
            candidates.push(Candidate {
                segment: FooterSegment {
                    text: name,
                    role: SegmentRole::Agent,
                    action: Some(FooterAction::AgentPicker),
                },
                priority: 2,
                min_width: 44,
            });
        }
    }
    if let Some(permissions) = facts.permissions.filter(|value| !value.is_empty()) {
        // Truncate the composed segment, not the bare value: prefixing
        // after truncation made the segment wider than the whole row.
        let text = margarita_ui::ui::truncate_end(
            &format!("permissions {}", crate::app::draw::safe_text(permissions)),
            usize::from(width),
        );
        if !text.is_empty() {
            candidates.push(Candidate {
                segment: FooterSegment {
                    text,
                    role: SegmentRole::Permissions,
                    action: None,
                },
                priority: 3,
                min_width: 64,
            });
        }
    }
    if let Some(model) = facts.model {
        let text = if width >= 90 {
            let variant = model
                .variant
                .as_ref()
                .map_or_else(String::new, |variant| format!("#{variant}"));
            format!(
                "{}/{}",
                crate::app::draw::safe_text(&model.provider_id),
                crate::app::draw::safe_text(&model.id)
            ) + &crate::app::draw::safe_text(&variant)
        } else {
            let variant = model
                .variant
                .as_ref()
                .map_or_else(String::new, |variant| format!("#{variant}"));
            format!(
                "{}{}",
                crate::app::draw::safe_text(&model.id),
                crate::app::draw::safe_text(&variant)
            )
        };
        candidates.push(Candidate {
            segment: FooterSegment {
                text: margarita_ui::ui::truncate_end(&text, usize::from(width)),
                role: SegmentRole::Model,
                action: Some(FooterAction::ModelPicker),
            },
            priority: 5,
            min_width: 64,
        });
    }
    let mut state = facts.state.label().to_owned();
    if facts.stale {
        state.push_str(" · stale");
    }
    candidates.push(Candidate {
        segment: FooterSegment {
            text: margarita_ui::ui::truncate_end(&state, usize::from(width)),
            role: SegmentRole::State,
            action: Some(FooterAction::Status),
        },
        priority: 0,
        min_width: 1,
    });
    if let Some(tokens) = facts.tokens.filter(|tokens| {
        tokens.input.is_finite()
            && tokens.output.is_finite()
            && (tokens.input > 0.0 || tokens.output > 0.0)
    }) {
        candidates.push(Candidate {
            segment: FooterSegment {
                text: format!(
                    "{} in/{} out",
                    compact(tokens.input),
                    compact(tokens.output)
                ),
                role: SegmentRole::Tokens,
                action: Some(FooterAction::Usage),
            },
            priority: 3,
            min_width: 1,
        });
    }
    if let Some(percent) = facts.usage_percent {
        candidates.push(Candidate {
            segment: FooterSegment {
                text: format!("lim {percent:.0}%"),
                role: SegmentRole::Limit,
                action: None,
            },
            priority: 3,
            min_width: 1,
        });
    }
    let cost = facts.cost.filter(|cost| cost.is_finite() && *cost >= 0.0);
    let cost_text = cost.map_or_else(|| "cost —".to_owned(), |cost| format!("${cost:.2}"));
    candidates.push(Candidate {
        segment: FooterSegment {
            text: cost_text,
            role: SegmentRole::Cost,
            action: Some(FooterAction::Usage),
        },
        priority: 4,
        min_width: 50,
    });
    if facts.queued > 0 {
        candidates.push(Candidate {
            segment: FooterSegment {
                text: format!("queued {}", facts.queued),
                role: SegmentRole::Queue,
                action: Some(FooterAction::QueueInspect),
            },
            priority: 1,
            min_width: 1,
        });
    }

    let eligible = candidates
        .iter()
        .filter(|candidate| candidate.min_width <= width)
        .collect::<Vec<_>>();
    let mut kept: Vec<FooterSegment> = Vec::new();
    let mut used = 0usize;
    let mut by_priority = eligible.clone();
    by_priority.sort_by_key(|candidate| candidate.priority);
    for candidate in by_priority {
        let mut segment = candidate.segment.clone();
        let separator = usize::from(!kept.is_empty()) * SEPARATOR.width();
        if segment.role == SegmentRole::Permissions {
            // A composed segment truncated to the full width still
            // cannot sit beside the higher-priority state segment, so
            // shrink it to the space actually remaining (when that
            // space meets its minimum) instead of dropping it unseen.
            let remaining = usize::from(width).saturating_sub(used + separator);
            if segment.text.width() > remaining {
                if remaining < usize::from(candidate.min_width) {
                    continue;
                }
                segment.text = margarita_ui::ui::truncate_end(&segment.text, remaining);
            }
        }
        let needed = segment.text.width() + separator;
        if used + needed <= usize::from(width) {
            used += needed;
            kept.push(segment);
        }
    }
    kept.sort_by_key(|segment| display_order(segment.role));
    kept
}

/// Right-hand footer parts after the left segments fit (C3-02).
/// Returns `(text, role, action)` parts in paint order (interruptible,
/// counts, manage) dropping manage first, then interruptible, when the
/// right side plus a 3-cell gap does not fit after `left_cells`.
#[must_use]
pub(crate) fn footer_right(
    facts: &FooterFacts<'_>,
    width: u16,
    left_cells: usize,
) -> Vec<FooterSegment> {
    let mut parts: Vec<FooterSegment> = Vec::new();
    if facts.interruptible {
        parts.push(FooterSegment {
            text: "esc to interrupt".to_owned(),
            role: SegmentRole::State,
            action: None,
        });
    }
    let mut counts = Vec::new();
    if facts.shells > 0 {
        counts.push(if facts.shells == 1 {
            "1 shell".to_owned()
        } else {
            format!("{} shells", facts.shells)
        });
    }
    if facts.agents > 0 {
        counts.push(if facts.agents == 1 {
            "1 agent".to_owned()
        } else {
            format!("{} agents", facts.agents)
        });
    }
    let has_counts = !counts.is_empty();
    if has_counts && facts.jobs_supported {
        parts.push(FooterSegment {
            text: counts.join(", "),
            role: SegmentRole::Background,
            action: Some(FooterAction::Jobs),
        });
    }
    if has_counts && facts.jobs_supported {
        parts.push(FooterSegment {
            text: "↓ to manage".to_owned(),
            role: SegmentRole::State,
            action: Some(FooterAction::Jobs),
        });
    }
    // Width rule: fits after left + 3 gap. Drop manage, then interruptible.
    let total = |items: &[FooterSegment]| -> usize {
        items.iter().map(|p| p.text.width()).sum::<usize>() + items.len().saturating_sub(1) * 3
    };
    let available = usize::from(width).saturating_sub(left_cells + 3);
    while parts.len() > 1 && total(&parts) > available {
        // drop ↓ to manage first; if only counts+interruptible, drop interruptible next
        if parts.last().is_some_and(|p| p.text == "↓ to manage") {
            parts.pop();
        } else if parts.first().is_some_and(|p| p.text == "esc to interrupt") && parts.len() > 1 {
            parts.remove(0);
        } else {
            break;
        }
    }
    if total(&parts) > available {
        // Keep counts as long as possible; if counts alone don't fit, drop all.
        let counts_only: Vec<FooterSegment> = parts
            .into_iter()
            .filter(|p| p.role == SegmentRole::Background)
            .collect();
        if !counts_only.is_empty() && total(&counts_only) <= available {
            return counts_only;
        }
        return Vec::new();
    }
    parts
}

fn display_order(role: SegmentRole) -> u8 {
    match role {
        SegmentRole::Agent => 0,
        SegmentRole::Permissions => 1,
        SegmentRole::Model => 2,
        SegmentRole::State => 3,
        SegmentRole::Tokens => 4,
        SegmentRole::Limit => 5,
        SegmentRole::Cost => 6,
        SegmentRole::Queue => 7,
        SegmentRole::Background => 8,
    }
}

/// Abbreviates a token count the way the footer has always shown it: one
/// decimal at M and above, whole thousands below, and an explicit marker for
/// a figure that is not a usable count.
fn compact(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "—".to_owned();
    }
    if value >= 1_000_000.0 {
        return format!("{:.1}M", value / 1_000_000.0);
    }
    if value >= 1_000.0 {
        return format!("{:.0}k", value / 1_000.0);
    }
    format!("{value:.0}")
}

/// The tightest usage-limit percentage a cached report can name, or `None`
/// when the report is absent, failed, or names no readable window. Mirrors
/// the popup's meter filter: a figure counts only when it is finite and not
/// negative. Several windows collapse to their highest, because the binding
/// limit is the one closest to its ceiling.
#[must_use]
pub(crate) fn cached_usage_percent(limits: Option<&Result<UsageReport, String>>) -> Option<f64> {
    let Ok(report) = limits? else { return None };
    report
        .accounts
        .iter()
        .flat_map(|account| account.meters.iter())
        .filter_map(|meter| meter.used_percent)
        .filter(|percent| percent.is_finite() && *percent >= 0.0)
        .reduce(f64::max)
}

/// Renders the projected segments as one line. This is the deterministic
/// assertion surface for the projection tests; the renderer paints styled
/// spans at the same cell positions it reports in its hit map.
#[cfg(test)]
#[must_use]
pub(crate) fn footer_text(segments: &[FooterSegment]) -> String {
    segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<Vec<_>>()
        .join(SEPARATOR)
}

#[cfg(test)]
mod tests {
    use harness_api::ModelRef;
    use harness_api::Usage;
    use harness_api::UsageAccount;
    use harness_api::UsageMeter;
    use harness_api::UsageReport;
    use unicode_width::UnicodeWidthStr;

    use super::footer_segments;
    use super::footer_text;
    use super::ExecutionState;
    use super::FooterAction;
    use super::FooterFacts;
    use super::SegmentRole;

    fn facts<'a>(
        agent: Option<&'a str>,
        model: Option<&'a ModelRef>,
        tokens: Option<&'a Usage>,
        cost: Option<f64>,
    ) -> FooterFacts<'a> {
        FooterFacts {
            agent,
            permissions: None,
            model,
            state: ExecutionState::Idle,
            queued: 0,
            interruptible: false,
            shells: 0,
            agents: 0,
            jobs_supported: true,
            tokens,
            usage_percent: None,
            cost,
            stale: false,
        }
    }

    #[test]
    fn server_text_is_sanitized_before_it_is_measured() {
        let facts = facts(Some("a\u{1}b"), None, None, None);
        let segments = footer_segments(&facts, 200);
        let agent = segments
            .iter()
            .find(|segment| segment.role == SegmentRole::Agent)
            .expect("agent segment");
        assert!(!agent.text.contains('\u{1}'), "{:?}", agent.text);
    }

    fn roles(width: u16, facts: &FooterFacts<'_>) -> Vec<SegmentRole> {
        footer_segments(facts, width)
            .into_iter()
            .map(|segment| segment.role)
            .collect()
    }

    #[test]
    fn reported_permissions_show_beside_the_agent_at_ordinary_widths() {
        let mut with_policy = facts(Some("build"), None, None, Some(1.25));
        with_policy.permissions = Some("never · sandbox read only");
        let segments = footer_segments(&with_policy, 160);
        let text = footer_text(&segments);
        assert!(
            text.contains("permissions never · sandbox read only"),
            "the reported policy rides the footer row: {text}"
        );
        assert!(
            segments
                .iter()
                .any(|segment| segment.role == SegmentRole::Permissions),
            "the policy is its own segment: {segments:?}"
        );
        let bare = facts(Some("build"), None, None, Some(1.25));
        assert!(
            !footer_text(&footer_segments(&bare, 160)).contains("permissions"),
            "no policy read yet means no invented segment"
        );
    }

    #[test]
    fn ordinary_width_shows_every_verified_figure() {
        let model = ModelRef {
            id: "qwen/model".to_owned(),
            provider_id: "local".to_owned(),
            variant: Some("high".to_owned()),
        };
        let tokens = Usage {
            input: 84_000.0,
            output: 12_000.0,
            ..Usage::default()
        };
        let line = footer_text(&footer_segments(
            &facts(Some("build"), Some(&model), Some(&tokens), Some(0.38)),
            120,
        ));
        assert!(line.contains("build"), "agent identity: {line}");
        assert!(
            line.contains("local/qwen/model#high"),
            "model identity: {line}"
        );
        assert!(
            line.contains("working") || line.contains("idle"),
            "state: {line}"
        );
        assert!(
            line.contains("84k in/12k out"),
            "lifetime tokens ride the footer again: {line}"
        );
        assert!(!line.contains("▶▶"), "no play glyph in footer: {line}");
        assert!(line.ends_with("$0.38"), "server-reported spend: {line}");
    }

    #[test]
    fn absent_usage_never_becomes_zero_or_a_fresh_looking_percentage() {
        let line = footer_text(&footer_segments(&facts(None, None, None, None), 100));
        assert!(
            line.contains("cost —"),
            "absent cost must be explicit: {line}"
        );
        assert!(
            !line.contains("0 in/0 out"),
            "absent tokens must not read as zero: {line}"
        );
        assert!(
            !line.contains('%'),
            "no percentage without a verified limit: {line}"
        );
    }

    #[test]
    fn cached_usage_limit_shows_its_percentage_only() {
        let mut input = facts(None, None, None, Some(0.38));
        input.usage_percent = Some(80.0);
        let line = footer_text(&footer_segments(&input, 120));
        assert!(
            line.contains("lim 80%"),
            "a cached report's percentage rides the footer: {line}"
        );
        let bare = facts(None, None, None, Some(0.38));
        assert!(
            !footer_text(&footer_segments(&bare, 120)).contains('%'),
            "no cached report means no percentage figure"
        );
    }

    #[test]
    fn the_cached_percent_takes_the_tightest_readable_window() {
        let report = UsageReport {
            accounts: vec![UsageAccount {
                meters: vec![
                    UsageMeter {
                        kind: "rolling".to_owned(),
                        used_percent: Some(42.0),
                        ..UsageMeter::default()
                    },
                    UsageMeter {
                        kind: "weekly".to_owned(),
                        used_percent: Some(61.0),
                        ..UsageMeter::default()
                    },
                    UsageMeter {
                        kind: "budget".to_owned(),
                        used_percent: None,
                        ..UsageMeter::default()
                    },
                ],
                ..UsageAccount::default()
            }],
            ..UsageReport::default()
        };
        let cached: Result<UsageReport, String> = Ok(report);
        assert_eq!(
            super::cached_usage_percent(Some(&cached)),
            Some(61.0),
            "the binding window is the highest readable percentage"
        );
        assert_eq!(
            super::cached_usage_percent(None),
            None,
            "no cache, no figure"
        );
        let failed: Result<UsageReport, String> = Err("down".to_owned());
        assert_eq!(
            super::cached_usage_percent(Some(&failed)),
            None,
            "a failed report names no figure"
        );
    }

    #[test]
    fn server_reported_zero_is_exact() {
        let line = footer_text(&footer_segments(&facts(None, None, None, Some(0.0)), 100));
        assert!(line.ends_with("$0.00"), "reported zero spend: {line}");
    }

    #[test]
    fn long_permissions_fit_as_a_truncated_composed_segment() {
        let long = "x".repeat(100);
        let mut input = facts(None, None, None, None);
        input.permissions = Some(&long);
        // 80 columns: the state segment (idle, priority 0) is kept
        // first, leaving 73 cells for a permissions segment that
        // meets its 64-cell minimum only by truncating the composed
        // text, prefix included.
        let segments = footer_segments(&input, 80);
        let segment = segments
            .iter()
            .find(|segment| segment.role == SegmentRole::Permissions)
            .expect("permissions segment fits at 80 columns: {segments:?}");
        assert!(
            segment.text.starts_with("permissions "),
            "composed segment: {}",
            segment.text
        );
        assert!(
            segment.text.width() <= 80 - "idle".width() - super::SEPARATOR.width(),
            "segment fits beside the state: {}",
            segment.text
        );
        assert!(segment.text.ends_with('…'), "{}", segment.text);
        let line = footer_text(&segments);
        assert!(line.width() <= 80, "whole row fits 80: {line}");
        // Below the 64-cell minimum the segment stays dropped.
        let narrow = footer_segments(&input, 63);
        assert!(
            !narrow
                .iter()
                .any(|segment| segment.role == SegmentRole::Permissions),
            "no permissions segment at 63: {narrow:?}"
        );
    }

    #[test]
    fn narrow_widths_keep_state_and_queue_but_drop_detail() {
        let mut input = facts(None, None, None, Some(1.25));
        input.state = ExecutionState::Working;
        input.queued = 3;
        let narrow = roles(40, &input);
        assert_eq!(narrow, [SegmentRole::State, SegmentRole::Queue]);
        let line = footer_text(&footer_segments(&input, 40));
        assert!(line.contains("working"), "state survives: {line}");
        assert!(
            line.contains("queued 3"),
            "actionable queue survives: {line}"
        );
        assert!(
            !line.contains('$'),
            "spend is dropped at 40 columns: {line}"
        );
    }

    #[test]
    fn mid_width_keeps_agent_and_money_but_shortens_the_model() {
        let model = ModelRef {
            id: "qwen/model".to_owned(),
            provider_id: "local".to_owned(),
            variant: Some("high".to_owned()),
        };
        let tokens = Usage {
            input: 84_000.0,
            output: 12_000.0,
            ..Usage::default()
        };
        let line = footer_text(&footer_segments(
            &facts(Some("build"), Some(&model), Some(&tokens), Some(0.38)),
            80,
        ));
        assert!(line.contains("build"), "agent survives at 80: {line}");
        assert!(line.contains("qwen/model#high"), "short model: {line}");
        assert!(
            !line.contains("local/"),
            "provider is dropped at 80: {line}"
        );
        assert!(line.contains("84k in/12k out"), "tokens ride at 80: {line}");
        assert!(line.ends_with("$0.38"), "spend survives at 80: {line}");
    }

    #[test]
    fn usage_segments_open_the_usage_popup_and_state_opens_status() {
        let model = ModelRef {
            id: "qwen/model".to_owned(),
            provider_id: "local".to_owned(),
            variant: None,
        };
        let tokens = Usage {
            input: 84_000.0,
            output: 12_000.0,
            ..Usage::default()
        };
        let segments = footer_segments(
            &facts(Some("build"), Some(&model), Some(&tokens), Some(0.38)),
            120,
        );
        let action = |role| {
            segments
                .iter()
                .find(|segment| segment.role == role)
                .and_then(|segment| segment.action)
        };
        assert_eq!(action(SegmentRole::State), Some(FooterAction::Status));
        assert_eq!(action(SegmentRole::Tokens), Some(FooterAction::Usage));
        assert_eq!(action(SegmentRole::Cost), Some(FooterAction::Usage));
    }

    #[test]
    fn only_visible_segments_carry_click_actions() {
        let segments = footer_segments(&facts(Some("build"), None, None, Some(0.0)), 40);
        assert_eq!(segments.len(), 1, "only state fits at 40 columns");
        assert_eq!(
            segments[0].role,
            SegmentRole::State,
            "agent is not painted at 40 columns"
        );
        assert_eq!(
            segments[0].action,
            Some(FooterAction::Status),
            "state still binds to status"
        );
        assert!(
            segments
                .iter()
                .all(|segment| segment.action.is_none() || segment.text.width() <= 40),
            "no painted action may overflow its row"
        );
    }

    #[test]
    fn right_side_shows_all_at_120_and_drops_hints_before_counts() {
        use super::footer_right;
        let mut input = facts(Some("build"), None, None, Some(0.38));
        input.interruptible = true;
        input.shells = 1;
        input.agents = 2;
        let left = footer_text(&footer_segments(&input, 120));
        let left_cells = left.width();
        let right = footer_right(&input, 120, left_cells);
        let texts: Vec<&str> = right.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            texts,
            ["esc to interrupt", "1 shell, 2 agents", "↓ to manage"],
            "{texts:?}"
        );
        assert_eq!(right[1].role, SegmentRole::Background);
        assert_eq!(right[1].action, Some(FooterAction::Jobs));
        assert_eq!(right[2].action, Some(FooterAction::Jobs));
        // At 60 the hints drop before counts: construct left_cells so only counts fit.
        let right60 = footer_right(&input, 60, 38);
        let texts60: Vec<&str> = right60.iter().map(|p| p.text.as_str()).collect();
        assert!(
            !texts60.contains(&"↓ to manage"),
            "manage dropped first: {texts60:?}"
        );
        // At 40 with a wide left, right side is gone.
        let right40 = footer_right(&input, 40, 34);
        assert!(
            right40.is_empty(),
            "gone at 40: {:?}",
            right40.iter().map(|p| &p.text).collect::<Vec<_>>()
        );
        // Counts wording singular/plural.
        let mut one = facts(None, None, None, Some(0.0));
        one.shells = 2;
        assert_eq!(footer_right(&one, 120, 0)[0].text, "2 shells");
    }

    #[test]
    fn unsupported_jobs_hide_the_counts_and_the_manage_action() {
        use super::footer_right;

        let mut input = facts(Some("build"), None, None, Some(0.38));
        input.interruptible = true;
        input.shells = 1;
        input.agents = 2;
        input.jobs_supported = false;
        let right = footer_right(&input, 120, 0);
        let texts: Vec<&str> = right.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            texts,
            ["esc to interrupt"],
            "no job counts and no manage hint without the Jobs feature: {texts:?}"
        );
        assert!(
            right.iter().all(|p| p.action != Some(FooterAction::Jobs)),
            "no hidden segment may carry the jobs action"
        );
        input.jobs_supported = true;
        let right = footer_right(&input, 120, 0);
        assert!(
            right.iter().any(|p| p.action == Some(FooterAction::Jobs)),
            "supported jobs keep their action"
        );
    }

    #[test]
    fn stale_state_is_marked_without_pretending_to_be_fresh() {
        let mut stale = facts(None, None, None, Some(0.0));
        stale.stale = true;
        let line = footer_text(&footer_segments(&stale, 100));
        assert!(line.contains("stale"), "staleness is visible: {line}");
    }
}
