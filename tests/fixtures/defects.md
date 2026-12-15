# Regression ledger

Each entry links an observed mismatch to its canonical fixture, its source,
the deterministic test that covers it, and the owning migration task. An entry
is closed only when the test passes against current source and the behaviour
was reviewed. Do not invert an assertion to close an entry.

| Case | Reference behaviour | Actual behaviour found | Source | Test | Severity | Task | Status |
|---|---|---|---|---|---|---|---|
| `large-diff` | One bounded selected preview plus a true "more edits" count | 400 edit patches were all painted, filling the transcript with a red/green wall | `docs/marg-rs-ui-migration-plan.md` Task 09 §7; `docs/05-conversation-rendering.md` | `test_support::tests::fixture_expectations_hold_in_the_matching_mode`, `transcript::tests::inline_diff_uses_full_width_add_remove_backgrounds` | P1 | 09 | Closed in `transcript.rs`: one bounded diff preview per row with a true hidden count; long lines wrap per the C2-06 decision below |
| `interrupted-work` | Interruption notice survives Detailed mode | `Marker` rows were filtered by `is_noisy_detailed_row`, so the interruption vanished | TS `src/ui/transcript-view.tsx:ExecutionMarkerView`; plan Task 04 §3 | `transcript::tests::detailed_view_filters_protocol_scaffolding_only` | P1 | 04 | Closed in `transcript.rs`: markers no longer filtered in Detailed |
| `interrupted-work` | The same notice should also be visible in Compact | Core `build_rows_from` only creates marker rows when `detailed`, so Compact still omits them | `core/crates/presentation/src/transcript.rs:948-954` | `test_support::tests::fixture_expectations_hold_in_the_matching_mode`, `transcript::tests::interrupted_marker_paints_with_result_gutter_in_compact` | P2 | C2-04 | Closed in `transcript.rs`: A7 publishes interruption markers in Compact and `content_lines` paints them with the `⎿` gutter |
| running turn | One inline orbit glyph, state-derived verb, dim elapsed metadata, one blank row above, scrolls away with history | The old marker was a plain `Running Ns` string in the notice strip, with no verb, no shimmer, no state, and no blank row | TS `src/domain/throbber.ts`, `src/ui/throbber-view.tsx`, `docs/21-throbber.md` | `throbber::tests::*`, `transcript::tests::running_marker_has_a_state_verb_and_scrolls_away_with_history` | P1 | 13 | Closed by `margarita/src/throbber.rs` and the transcript marker rewrite |
| `shell-running-done-failed` | A finished shell is inspectable past a three-line tail | The presentation row carries only three tail lines, so Detailed could not show more | TS `src/domain/transcript.ts:boundedTailPreview`; plan Task 11 §3 | `transcript::tests::detailed_shell_reads_canonical_body_and_reports_omitted_lines` | P1 | 11 | Closed in `transcript.rs`: Detailed reads the canonical body with a bounded, capped scan |
| `live-stream-mixed-part` | A streamed assistant response projects as one consistent row sequence | Live OpenCode 2.4.3 rejected an update with `content ordinal 0 has an inconsistent part kind` while a long response streamed; the final text still painted, but the update was dropped | `docs/live-evidence/2026-12-04-m4-attempts.txt`; OpenCode stream part events | `conversations::tests::per_kind_ordinals_interleave_without_rejection` (OpenClient) | P1 | T6/T8 | Open at the pinned revision: the reproducer passes against the local OpenClient checkout at `c24868df91ae426ae9557da28fff3958acd93c7b` (current OpenClient main; run 2026-12-15, audit #82) but does not exist at Margarita's pinned `b91dade`, so this closes only when the pin bump lands it. That bump is blocked on pushing OpenClient main: the fix exists only in the local OpenClient checkout, and this workstream cannot push it. Until then the local `[patch]` table in Cargo.toml stays, because local builds require it, which is also why this stayed invisible |

## Notes

- Real-terminal screenshots are not claimed. The user's terminal is live and
  must not be disrupted; `TestBackend` cell buffers are the evidence here.
- C2-06 (owner decision, recorded 2026-12-04): the reference diff wrapping replaces Task 09's clip-only rule. Long diff lines now wrap with the marker repeated and backgrounds padded to width (`diff_view::paint`). The `large-diff` case stays bounded with a true hidden count.

The corpus changed on purpose during the 2026-12-15 adversarial audit, and
the changes are worth stating plainly because the digest in
`tests/corpus.rs` moved with them. `two-servers-same-id` now carries one
item per named server and the loader qualifies each under its own server
identity. `moved-project`, `stale-offline-snapshot` and
`usage-before-after-compaction` pin the location, stale label and
post-compaction usage the loader carries, instead of echoing their own
body text. `huge-minified-json` grew from 46 characters to a payload
thousands of cells wide. `non-ascii-paths` asserts the rendered wide
filename. Row budgets now bound laid-out lines per row before viewport
clipping, per child in Detailed listings where every child is shown on
purpose, rather than counting rows inside a buffer that cannot exceed
its own height.
