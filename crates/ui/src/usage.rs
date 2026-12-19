//! Truthful `/usage` formatting from the shared usage projection.
//!
//! Spend comes from [`projection::usage::UsageSnapshot`]; limit windows come
//! from the harness's [`harness_api::UsageReport`]. Missing values are named
//! rather than shown as zero, and loaded-only history is labelled so a partial
//! count cannot pass for a lifetime total.

use harness_api::UsageAccount;
use harness_api::UsageReport;
use projection::usage::Context;
use projection::usage::UsageSnapshot;
use ratatui::text::Line;

/// Formats one usage snapshot as the bounded popup's lines.
#[must_use]
pub fn lines(usage: &UsageSnapshot) -> Vec<Line<'static>> {
    // C3-09: key_value rows (key DIM, value TEXT), key column = longest key + 2.
    // Tokens live here (footer dropped them, C3-02). A5 current_turn included;
    // unknown is written "unknown", never 0.
    let kv = |key: &str, value: String| crate::ui::key_value(key, &value, 13);
    let mut lines = Vec::new();
    lines.push(kv(
        "Context",
        match &usage.context {
            Context::Unknown => "not measured".to_owned(),
            Context::AwaitingStep => "awaiting a step after compaction".to_owned(),
            Context::Measured {
                tokens,
                limit: Some(limit),
                percent: Some(percent),
                model,
            } => {
                let model = model
                    .as_ref()
                    .map(|m| format!(" · {}/{}", m.provider, m.model))
                    .unwrap_or_default();
                let percent_text = if percent.is_finite() && *percent >= 0.0 {
                    format!("{percent:.0}%")
                } else {
                    "unknown".to_owned()
                };
                format!(
                    "{} / {} tokens ({percent_text}){model}",
                    number(*tokens),
                    number(*limit as f64)
                )
            }
            Context::Measured { tokens, model, .. } => {
                let model = model
                    .as_ref()
                    .map(|m| format!(" · {}/{}", m.provider, m.model))
                    .unwrap_or_default();
                format!("{} tokens · limit unknown{model}", number(*tokens))
            }
        },
    ));
    let lifetime = &usage.lifetime;
    lines.push(kv("Input", number(lifetime.input)));
    lines.push(kv("Output", number(lifetime.output)));
    lines.push(kv("Reasoning", number(lifetime.reasoning)));
    lines.push(kv("Cache read", number(lifetime.cache_read)));
    lines.push(kv("Cache write", number(lifetime.cache_write)));
    lines.push(kv(
        "Cost",
        match usage.cost {
            Some(cost) if cost.is_finite() && cost >= 0.0 => format!("${cost:.4}"),
            Some(_) => "unknown".to_owned(),
            None => "not reported".to_owned(),
        },
    ));
    lines.push(kv(
        "Latest step",
        match &usage.messages.latest_step {
            Some(step) => format!("{} tokens", number(step.tokens)),
            None => "no step with usage loaded".to_owned(),
        },
    ));
    match usage.messages.current_turn {
        Some(turn) => {
            lines.push(kv(
                "Current turn",
                format!(
                    "{} output · {} reasoning · {} steps",
                    number(turn.output_tokens),
                    number(turn.reasoning_tokens),
                    turn.steps
                ),
            ));
        }
        None => lines.push(kv("Current turn", "unknown".to_owned())),
    }
    if let Some(tokens) = usage.messages.since_compaction {
        lines.push(kv("Since compaction", format!("{} tokens", number(tokens))));
    }
    let activity = &usage.messages.activity;
    lines.push(kv(
        "Activity",
        format!(
            "{} turns · {} tool calls · {} failed",
            activity.completed_turns, activity.tool_calls, activity.failed
        ),
    ));
    lines.push(kv(
        "History",
        format!(
            "{}{}",
            if usage.loaded_only {
                "loaded history only"
            } else {
                "complete"
            },
            if usage.stale { " · may be stale" } else { "" }
        ),
    ));
    lines
}

/// Formats the usage report as the same popup's continuation.
///
/// `None` means the read is still in flight; a report with no meters means
/// the server reported no windows, which is different from a failed or
/// unknown figure. Report fields the neutral model does not name stay in the
/// model's `extra`; a human-facing view is not the place to dump raw JSON.
#[must_use]
pub fn limit_lines(limits: Option<&Result<UsageReport, String>>) -> Vec<Line<'static>> {
    let kv = |key: &str, value: &str| crate::ui::key_value(key, value, 13);
    let Some(result) = limits else {
        return vec![kv("Limits", "reading usage windows…")];
    };
    let report = match result {
        Ok(report) if meter_count(report) == 0 => {
            return vec![kv("Limits", "no usage windows reported")];
        }
        Ok(report) => report,
        Err(reason) => return vec![kv("Limits", &format!("unavailable · {reason}"))],
    };
    let meters = meter_count(report);
    let mut lines = vec![kv(
        "Limits",
        &format!(
            "{meters} usage window{}",
            if meters == 1 { "" } else { "s" }
        ),
    )];
    let named_accounts = report.accounts.len() > 1;
    for account in &report.accounts {
        let prefix = if named_accounts {
            format!("{} · ", account_label(account))
        } else {
            String::new()
        };
        for meter in &account.meters {
            let mut identity = meter.kind.clone();
            if let Some(label) = &meter.label {
                identity.push_str(" · ");
                identity.push_str(label);
            }
            let window = match meter.window_minutes {
                Some(minutes) => format!("{identity} ({})", window_label(minutes)),
                None => identity,
            };
            let used = match meter.used_percent {
                Some(percent) if percent.is_finite() && percent >= 0.0 => {
                    format!("{percent:.0}% used")
                }
                _ => "used unknown".to_owned(),
            };
            let reset = match meter.resets_at {
                Some(epoch) => reset_label(epoch),
                None => "reset unknown".to_owned(),
            };
            let limited = match meter.limited {
                Some(true) => " · limited",
                _ => "",
            };
            lines.push(kv(
                "",
                &format!("{prefix}{window} · {used} · {reset}{limited}"),
            ));
        }
    }
    lines
}

/// The report's meters across every account; the popup's header counts them.
fn meter_count(report: &UsageReport) -> usize {
    report
        .accounts
        .iter()
        .map(|account| account.meters.len())
        .sum()
}

/// How a meter line names its account: the harness's display name, else its
/// identifier, else the generic word. Only shown when there is more than one
/// account, so the common single-account report keeps its flat shape.
fn account_label(account: &UsageAccount) -> String {
    account
        .name
        .as_deref()
        .or(account.id.as_deref())
        .unwrap_or("account")
        .to_owned()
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
/// as a negative countdown. The report carries the instant in seconds with
/// fractional precision, so the countdown is computed in seconds too.
fn reset_label(epoch: f64) -> String {
    if !epoch.is_finite() {
        return "reset unknown".to_owned();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |duration| duration.as_secs_f64());
    let remaining = epoch - now;
    if remaining <= 0.0 {
        return "reset due".to_owned();
    }
    let hours = (remaining / 3_600.0) as i64;
    let minutes = ((remaining % 3_600.0) / 60.0) as i64;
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
    use harness_api::UsageAccount;
    use harness_api::UsageMeter;
    use harness_api::UsageReport;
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
            cost: Some(1.2345),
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
        // C3-09 key_value rows: key padded to 13, DIM key / TEXT value (paint-checked in draw tests).
        assert_eq!(text[0], "Context      12,345 / 200,000 tokens (6%)");
        assert!(
            text.iter()
                .any(|l| l.contains("Input") && l.contains("1,234,567")),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|l| l.contains("Output") && l.contains("8,901")),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|l| l.contains("Cost") && l.contains("$1.2345")),
            "{text:?}"
        );
        assert!(text.iter().any(|l| l.contains("Latest step")), "{text:?}");
        assert!(
            text.iter()
                .any(|l| l.contains("Current turn") && l.contains("unknown")),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|l| l.contains("loaded history only · may be stale")),
            "{text:?}"
        );
    }

    #[test]
    fn a_non_finite_percent_is_shown_as_unknown_not_nan() {
        let text = lines(&UsageSnapshot {
            lifetime: Usage::default(),
            cost: None,
            context: Context::Measured {
                tokens: 10.0,
                limit: Some(100),
                percent: Some(f64::NAN),
                model: None,
            },
            messages: MessageUsage::default(),
            loaded_only: false,
            stale: false,
        })
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
        assert!(text[0].contains("unknown"), "{:?}", text);
        assert!(!text[0].contains("NaN"), "{:?}", text);
    }

    #[test]
    fn unknown_values_are_never_shown_as_zero() {
        let usage = UsageSnapshot {
            lifetime: Usage::default(),
            cost: None,
            context: Context::Unknown,
            messages: MessageUsage::default(),
            loaded_only: false,
            stale: false,
        };
        let text = lines(&usage)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Context      not measured");
        assert!(
            text.iter()
                .any(|l| l.contains("Cost") && l.contains("not reported")),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|l| l.contains("Current turn") && l.contains("unknown")),
            "never 0: {text:?}"
        );
        assert!(
            !text
                .iter()
                .any(|l| l.contains("Current turn") && l.contains(" 0 ")),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|l| l.trim_start().starts_with("History") && l.contains("complete")),
            "{text:?}"
        );
    }

    #[test]
    fn usage_windows_keep_unknown_fields_named() {
        let report = UsageReport {
            accounts: vec![UsageAccount {
                meters: vec![
                    UsageMeter {
                        kind: "rolling".to_owned(),
                        window_minutes: Some(300),
                        used_percent: Some(42.0),
                        ..UsageMeter::default()
                    },
                    UsageMeter {
                        kind: "weekly".to_owned(),
                        used_percent: Some(7.0),
                        resets_at: Some(1.0),
                        ..UsageMeter::default()
                    },
                ],
                ..UsageAccount::default()
            }],
            ..UsageReport::default()
        };
        let text = super::limit_lines(Some(&Ok(report)))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Limits       2 usage windows");
        assert!(
            text[1].contains("rolling (5-hour) · 42% used · reset unknown"),
            "{text:?}"
        );
        assert!(text[2].contains("weekly · 7% used · reset due"), "{text:?}");
        let empty = super::limit_lines(Some(&Ok(UsageReport::default())))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(empty, ["Limits       no usage windows reported"]);
        let failed = super::limit_lines(Some(&Err("offline".to_owned())))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(failed, ["Limits       unavailable · offline"]);
        assert_eq!(
            super::limit_lines(None)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["Limits       reading usage windows…"]
        );
    }

    #[test]
    fn a_limited_meter_is_flagged_and_budgets_keep_their_label() {
        // One account: the meter line keeps the flat shape, a budget names
        // itself with its label, and a non-finite reset is named unknown
        // rather than counted down.
        let single = UsageReport {
            accounts: vec![UsageAccount {
                name: Some("work".to_owned()),
                meters: vec![UsageMeter {
                    kind: "budget".to_owned(),
                    label: Some("monthly_cap".to_owned()),
                    resets_at: Some(f64::NAN),
                    ..UsageMeter::default()
                }],
                ..UsageAccount::default()
            }],
            ..UsageReport::default()
        };
        let text = super::limit_lines(Some(&Ok(single)))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Limits       1 usage window");
        assert!(
            text[1].contains("budget · monthly_cap · used unknown · reset unknown"),
            "{text:?}"
        );

        // More than one account: each meter line is prefixed with the
        // account's name or identifier, and a meter the harness is currently
        // limiting is flagged.
        let multi = UsageReport {
            accounts: vec![
                UsageAccount {
                    name: Some("work".to_owned()),
                    meters: vec![UsageMeter {
                        kind: "rolling".to_owned(),
                        limited: Some(true),
                        used_percent: Some(100.0),
                        ..UsageMeter::default()
                    }],
                    ..UsageAccount::default()
                },
                UsageAccount {
                    id: Some("acct_2".to_owned()),
                    meters: vec![UsageMeter {
                        kind: "monthly".to_owned(),
                        window_minutes: Some(43_200),
                        used_percent: Some(61.0),
                        resets_at: Some(f64::NAN),
                        ..UsageMeter::default()
                    }],
                    ..UsageAccount::default()
                },
            ],
            ..UsageReport::default()
        };
        let text = super::limit_lines(Some(&Ok(multi)))
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert_eq!(text[0], "Limits       2 usage windows");
        assert!(
            text[1].contains("work · rolling · 100% used · reset unknown · limited"),
            "{text:?}"
        );
        assert!(
            text[2].contains("acct_2 · monthly (30-day) · 61% used · reset unknown"),
            "{text:?}"
        );
    }

    #[test]
    fn a_reported_zero_cost_is_shown_as_zero_not_unreported() {
        let usage = UsageSnapshot {
            lifetime: Usage::default(),
            cost: Some(0.0),
            context: Context::Unknown,
            messages: MessageUsage::default(),
            loaded_only: false,
            stale: false,
        };
        let text = lines(&usage)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(
            text.iter()
                .any(|l| l.contains("Cost") && l.contains("$0.0000")),
            "a reported zero is a real figure: {text:?}"
        );
        assert!(
            !text.iter().any(|l| l.contains("not reported")),
            "a reported zero must not read as unreported: {text:?}"
        );
    }

    #[test]
    fn a_measured_step_without_a_catalog_limit_says_so() {
        let usage = UsageSnapshot {
            lifetime: Usage::default(),
            cost: None,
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
        assert_eq!(text[0], "Context      42 tokens · limit unknown");
        assert!(text.iter().any(|line| line.contains("99 tokens")));
    }
}
