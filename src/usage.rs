//! Truthful `/usage` formatting from the shared usage projection.
//!
//! Every number here comes from [`projection::usage::UsageSnapshot`]. Missing
//! values are named rather than shown as zero, and loaded-only history is
//! labelled so a partial count cannot pass for a lifetime total.

use projection::usage::Context;
use projection::usage::UsageSnapshot;
use ratatui::text::Line;

/// Formats one usage snapshot as the bounded popup's lines.
#[must_use]
pub fn lines(usage: &UsageSnapshot) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    lines.push(Line::from(match &usage.context {
        Context::Unknown => "Context    not measured".to_owned(),
        Context::AwaitingStep => "Context    awaiting a step after compaction".to_owned(),
        Context::Measured {
            tokens,
            limit: Some(limit),
            percent: Some(percent),
            model,
        } => {
            let model = model
                .as_ref()
                .map(|model| format!(" · {}/{}", model.provider, model.model))
                .unwrap_or_default();
            format!(
                "Context    {} / {} tokens ({percent:.0}%){model}",
                number(*tokens),
                number(*limit as f64)
            )
        }
        Context::Measured {
            tokens,
            limit: _,
            percent: _,
            model,
        } => {
            let model = model
                .as_ref()
                .map(|model| format!(" · {}/{}", model.provider, model.model))
                .unwrap_or_default();
            format!(
                "Context    {} tokens · limit unknown{model}",
                number(*tokens)
            )
        }
    }));
    let lifetime = &usage.lifetime;
    lines.push(Line::from(format!(
        "Lifetime   in {} · out {} · reasoning {}",
        number(lifetime.input),
        number(lifetime.output),
        number(lifetime.reasoning)
    )));
    lines.push(Line::from(format!(
        "           cache read {} · write {}",
        number(lifetime.cache_read),
        number(lifetime.cache_write)
    )));
    lines.push(Line::from(if usage.cost.is_finite() && usage.cost > 0.0 {
        format!("Cost       ${:.4}", usage.cost)
    } else {
        "Cost       not reported".to_owned()
    }));
    lines.push(Line::from(match &usage.messages.latest_step {
        Some(step) => format!("Latest     {} tokens", number(step.tokens)),
        None => "Latest     no step with usage loaded".to_owned(),
    }));
    if let Some(tokens) = usage.messages.since_compaction {
        lines.push(Line::from(format!(
            "Compact    {} tokens since the last compaction",
            number(tokens)
        )));
    }
    let activity = &usage.messages.activity;
    lines.push(Line::from(format!(
        "Activity   {} turns · {} tool calls · {} failed",
        activity.completed_turns, activity.tool_calls, activity.failed
    )));
    lines.push(Line::from(format!(
        "History    {}{}",
        if usage.loaded_only {
            "loaded history only"
        } else {
            "complete"
        },
        if usage.stale { " · may be stale" } else { "" }
    )));
    lines
}

/// Formats the account's usage windows as the same popup's continuation.
///
/// `None` means the read is still in flight; an empty list means the server
/// reported no windows, which is different from a failed or unknown figure.
#[must_use]
pub fn limit_lines(
    limits: Option<&Result<Vec<harness_api::UsageLimit>, String>>,
) -> Vec<Line<'static>> {
    let Some(result) = limits else {
        return vec![Line::from("Limits     reading usage windows…")];
    };
    let limits = match result {
        Ok(limits) if limits.is_empty() => {
            return vec![Line::from("Limits     no usage windows reported")];
        }
        Ok(limits) => limits,
        Err(reason) => {
            return vec![Line::from(format!("Limits     unavailable · {reason}"))];
        }
    };
    let mut lines = vec![Line::from(format!(
        "Limits     {} usage window{}",
        limits.len(),
        if limits.len() == 1 { "" } else { "s" }
    ))];
    for limit in limits {
        let window = match limit.window_minutes {
            Some(minutes) => window_label(minutes),
            None => "window unknown".to_owned(),
        };
        let reset = match limit.resets_at {
            Some(epoch) => reset_label(epoch),
            None => "reset unknown".to_owned(),
        };
        lines.push(Line::from(format!(
            "           {window} · {}% used · {reset}",
            limit.used_percent
        )));
    }
    lines
}

/// One human window length, keeping the reported minutes exact when they do
/// not divide evenly into hours or days.
fn window_label(minutes: u64) -> String {
    if minutes == 0 {
        "window unknown".to_owned()
    } else if minutes.is_multiple_of(1_440) {
        format!("{}-day", minutes / 1_440)
    } else if minutes.is_multiple_of(60) {
        format!("{}-hour", minutes / 60)
    } else {
        format!("{minutes}-minute")
    }
}

/// A reset time relative to now; an elapsed reset is named rather than shown
/// as a negative countdown.
fn reset_label(epoch: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        });
    let remaining = epoch.saturating_sub(now);
    if remaining <= 0 {
        return "reset due".to_owned();
    }
    let hours = remaining / 3_600;
    let minutes = (remaining % 3_600) / 60;
    if hours > 0 {
        format!("resets in {hours}h {minutes}m")
    } else {
        format!("resets in {minutes}m")
    }
}

/// Groups a finite, non-negative count in threes; fractions are rounded.
fn number(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "unknown".to_owned();
    }
    let text = format!("{value:.0}");
    let mut grouped = String::with_capacity(text.len() + text.len() / 3);
    for (index, character) in text.chars().enumerate() {
        if index > 0 && (text.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(character);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use harness_api::Usage;
    use projection::usage::Context;
    use projection::usage::MessageUsage;
    use projection::usage::UsageSnapshot;

    use super::lines;

    fn collapsed() -> Vec<String> {
        lines(&UsageSnapshot {
            lifetime: Usage {
                input: 1_234_567.0,
                output: 8_901.0,
                reasoning: 0.0,
                cache_read: 45_000.0,
                cache_write: 0.0,
            },
            cost: 1.2345,
            context: Context::Measured {
                tokens: 12_345.0,
                limit: Some(200_000),
                percent: Some(6.1725),
                model: None,
            },
            messages: MessageUsage::default(),
            loaded_only: true,
            stale: true,
        })
        .iter()
        .map(ToString::to_string)
        .collect()
    }

    #[test]
    fn every_reported_figure_is_shown_and_partial_history_is_named() {
        let text = collapsed();
        assert_eq!(text[0], "Context    12,345 / 200,000 tokens (6%)");
        assert_eq!(text[1], "Lifetime   in 1,234,567 · out 8,901 · reasoning 0");
        assert_eq!(text[3], "Cost       $1.2345");
        assert_eq!(text[4], "Latest     no step with usage loaded");
        assert!(text[6].contains("loaded history only · may be stale"));
    }

    #[test]
    fn unknown_values_are_never_shown_as_zero() {
        let usage = UsageSnapshot {
            lifetime: Usage::default(),
            cost: 0.0,
            context: Context::Unknown,
            messages: MessageUsage::default(),
            loaded_only: false,
            stale: false,
        };
        let text = lines(&usage)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Context    not measured");
        assert_eq!(text[3], "Cost       not reported");
        assert_eq!(text[6], "History    complete");
    }

    #[test]
    fn usage_windows_keep_unknown_fields_named() {
        let limits = vec![
            harness_api::UsageLimit {
                window_minutes: Some(300),
                used_percent: 42,
                resets_at: None,
            },
            harness_api::UsageLimit {
                window_minutes: None,
                used_percent: 7,
                resets_at: Some(1),
            },
        ];
        let text = super::limit_lines(Some(&Ok(limits)))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Limits     2 usage windows");
        assert_eq!(text[1], "           5-hour · 42% used · reset unknown");
        assert_eq!(text[2], "           window unknown · 7% used · reset due");
        let empty = super::limit_lines(Some(&Ok(Vec::new())))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(empty, ["Limits     no usage windows reported"]);
        let failed = super::limit_lines(Some(&Err("offline".to_owned())))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(failed, ["Limits     unavailable · offline"]);
        assert_eq!(
            super::limit_lines(None)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["Limits     reading usage windows…"]
        );
    }

    #[test]
    fn a_measured_step_without_a_catalog_limit_says_so() {
        let usage = UsageSnapshot {
            lifetime: Usage::default(),
            cost: 0.0,
            context: Context::Measured {
                tokens: 42.0,
                limit: None,
                percent: None,
                model: None,
            },
            messages: MessageUsage {
                since_compaction: Some(99.0),
                ..MessageUsage::default()
            },
            loaded_only: false,
            stale: false,
        };
        let text = lines(&usage)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Context    42 tokens · limit unknown");
        assert!(text.iter().any(|line| line.contains("99 tokens since")));
    }
}
