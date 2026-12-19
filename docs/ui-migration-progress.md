# marg-rs UI migration — working progress record

This file is the running task-completion record for
`docs/marg-rs-ui-migration-plan.md`. It records only work that is in a commit
and whose verification output was actually observed. Anything still open is
listed in the gap ledger at the end; nothing there is claimed as done.

## Baseline and boundaries

- Plan baseline: `1d3d186` (`margarita/`, `core/`), TS reference `fe21213`.
- Commits on top of the plan baseline, oldest first: `dc24e0f`, `a3ffa8d`,
  `7363c24`, `03a7c5a`, `479cdad`, `0b3c2f5`, `1556230`, `8353039`, `6103dbf`,
  `bb33a32`, `a3be559`, `e7216fd`, `9885633`, `bd709a7`, `cc6e294`, `7ad01a6`.
  Earlier prep work already in the baseline lineage includes `88c6304`
  (stoppable child jobs), `452e6d1` (scroll/anchor and agent/effort cycles),
  and `1d3d186` (reference-style groups and shell rows).
- Only the `margarita/` workspace was modified by the work recorded here.
  Concurrent, unrelated changes in `core/`, `sandcat/`, and untracked session
  notes were deliberately not staged or committed.
- Dependency boundary unchanged: no new framework; `unicode-width` was already
  a direct dependency and is used only for terminal-cell measurement.

## Verification actually run

Run from `margarita/` because the user's running client locks the default
debug/release executables. The `x86_64-pc-windows-gnu` target-qualified paths
link a separate binary and never stop or replace the user's process.

```text
cargo fmt --all -- --check                                      clean
cargo clippy --workspace --all-targets --locked \
  --target x86_64-pc-windows-gnu -- -D warnings                 clean
cargo test --workspace --locked \
  --target x86_64-pc-windows-gnu
  unit:        66 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
  integration:  2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

Earlier milestones used the same commands with fewer tests (47, 48, 55, 56,
57, 58, 59, 60, 62, 63, 64, 66 unit tests). Normal-target `cargo test` failed only with
`failed to remove file ... target\debug\margarita.exe ... Access is denied`,
caused by the user's live client; it is not a source failure.

Real Windows-terminal screenshots are intentionally not claimed: the terminal
is owned by the user and must not be disrupted. `TestBackend` buffer assertions
are supplied for each layout change instead.

---

## TASK 04/06 — Detailed activity exposes child evidence

- **Base → new SHA:** `dc24e0f` → `03a7c5a`
- **Files:** `margarita/src/transcript.rs`
- **Contract:** Ctrl+O must show actual tool results, not only group labels and
  statuses; failures stay visible and previews are bounded.
- **Implemented:** `group_lines()` takes the display mode. An expanded group in
  Detailed paints up to three physical rows from each child's retained result
  under a hanging gutter, clips each row to the allocated cells, reports omitted
  result lines, and keeps server truncation distinct from frontend clipping.
  Failure continuations keep their first actionable line ahead of the result.
- **Not implemented:** a full Inspector route for arbitrary retained payloads.
- **Positive test:** `detailed_expanded_group_shows_bounded_child_results_not_only_labels`.
- **Negative tests:** `nested_children_page_failures_first_and_report_true_totals`,
  `detailed_view_filters_protocol_scaffolding_only`.
- **Compact/Detailed:** compact is unchanged; Detailed gains result evidence.
- **Commit:** `03a7c5a`

## TASK 07 — Nested Code Mode children paged in bounded rows

- **Base → new SHA:** `1d3d186` → `dc24e0f`
- **Files:** `margarita/src/transcript.rs`, `margarita/src/app.rs`,
  `margarita/src/app/draw.rs`
- **Contract:** one aggregate physical-row budget; failures prioritized; true
  totals; `[`/`]` only while the composer is empty.
- **Implemented:** failure-first page ordering, source order restored per page,
  `showing N of M nested calls · failed/running/completed` summary, 1-based
  `page P of Q · [/] page`, wrap in both directions, per-presentation-row page
  state cleared on session change.
- **Positive/negative test:** `nested_children_page_failures_first_and_report_true_totals`
  (also covers the single-page no-op).
- **Commit:** `dc24e0f`

## TASK 09 — Bounded, clip-only inline diff painter

- **Base → new SHA:** `0b3c2f5` → `1556230`
- **Files:** `margarita/src/transcript.rs`
- **Contract:** diff lines occupy one physical row, are clipped at the code
  column, and add/remove backgrounds reach exactly the allocated right edge.
- **Implemented:** `diff_row_line()` builds `LayoutLine`s directly instead of
  routing patch text through the prose wrapper; padding carries the same row
  style; `clip()` reserves the ellipsis cell so a clipped row never overflows.
  No line numbers are invented because `DiffLine` carries none.
- **Positive/negative tests:** `transcript::tests::inline_diff_uses_full_width_add_remove_backgrounds`
  (add/remove backgrounds reach the allocated right edge). Long diff lines now
  wrap under the C2-06 decision recorded in `tests/fixtures/defects.md`, so the
  clip-only wording above is historical on that point.
- **Commit:** `1556230`

## TASK 11 — Shell live/final lifecycle

- **Base → new SHA:** `03a7c5a` → `479cdad`
- **Files:** `margarita/src/transcript.rs`
- **Contract:** finished shells must be inspectable beyond three lines; live
  shells show the newest output; server truncation is explicit.
- **Implemented:** compact running shells show five newest lines, compact
  finished shells three; Detailed reads a capped prefix of the canonical item
  body (20 rows, 48 expanded) and reports the exact number of omitted lines.
  Server truncation remains a separate notice. The line scan is capped so
  preview cost does not grow with payload size.
- **Positive/negative tests:** `detailed_shell_reads_canonical_body_and_reports_omitted_lines`,
  `running_shells_show_status_gutter_and_truncation`,
  `background_hint_waits_for_a_long_running_shell`.
- **Commit:** `479cdad`

## TASK 13 — Running turn marker in the transcript

- **Base → new SHA:** `479cdad` → `0b3c2f5`
- **Files:** `margarita/src/transcript.rs`, `margarita/src/app/draw.rs`
- **Contract:** the orbital marker belongs to the live turn, not the notice
  strip, and never moves the composer.
- **Implemented:** `TranscriptView::set_activity()` owns a typed label and
  `render_tail()` paints it as the last transcript row while following the
  tail, reserving one viewport row so it cannot hide the newest output. The
  four Margarita orbit frames and reduced-motion static dot are unchanged.
- **Positive tests:** `running_turn_marker_is_painted_inside_the_transcript_viewport`,
  `activity_spinner_uses_margarita_orbit_frames`.
- **Commit:** `0b3c2f5`

## TASK 14 — One width-aware footer from server facts

- **Base → new SHA:** `a3ffa8d` → `7363c24`
- **Files:** new `margarita/src/footer.rs`, `app.rs`, `app/draw.rs`,
  `app/operations.rs`, `main.rs`
- **Contract:** one stable row; verified tokens/cost/state; no invented
  percentage; absent data is explicit; only visible actions are clickable.
- **Implemented:** pure `FooterFacts → FooterSegment` projection with a fixed
  width-priority table. Ordinary widths show agent, model/provider/variant,
  state, lifetime `in/out`, and server spend; absent spend reads `cost —` and
  reported zero reads `$0.00`. Narrow widths drop detail in priority order while
  state and an actionable queue survive. Hit rectangles are rebuilt after
  degradation, and a click binds only to a painted segment.
- **Positive tests:** `ordinary_width_shows_every_verified_figure`,
  `mid_width_keeps_agent_and_money_but_shortens_the_model`,
  `server_reported_zero_is_exact`, `stale_state_is_marked_without_pretending_to_be_fresh`.
- **Negative tests:** `absent_usage_never_becomes_zero_or_a_fresh_looking_percentage`,
  `narrow_widths_keep_state_and_queue_but_drop_detail`,
  `only_visible_segments_carry_click_actions`,
  `footer_stays_one_row_and_degrades_without_overflow` (120 and 40 columns).
- **Commit:** `7363c24`

## TASK 17 (partial) — Overview composer destination

- **Base → new SHA:** `8353039` → `6103dbf`
- **Files:** `margarita/src/app/draw.rs`
- **Implemented:** empty overview composer now reads `New session in <folder>`
  from the same selected project target that creates the session.
- **Test:** `overview_has_tabs_and_uses_the_same_bottom_composer`.
- **Commit:** `6103dbf`

## TASK 19 — Markdown tables in display cells

- **Base → new SHA:** `1556230` → `8353039`
- **Files:** `margarita/src/transcript.rs`, `margarita/src/transcript/markdown.rs`
- **Contract:** no `' │ '` stream scrambled by the word wrapper; measure cell
  display widths; degrade by clipping when narrow.
- **Implemented:** table events are buffered and laid out once with measured,
  proportionally shrunk column widths; each emitted row fits one physical line
  with aligned borders and a clipped-cell ellipsis.
- **Positive tests:** `tables_stay_aligned_and_within_the_available_width`,
  `narrow_tables_clip_cells_without_overflowing`.
- **Negative tests:** `loose_lists_keep_their_markers`,
  `formats_late_markup_and_keeps_code_literal`.
- **Commit:** `8353039`

## Cross-cutting — portable reader drafts

- **Base → new SHA:** `dc24e0f` → `a3ffa8d`
- **Files:** `draft_store.rs`, `service.rs`, `main.rs`, `app.rs`,
  `app/operations.rs`, `app/draw.rs`
- **Contract:** the server owns admitted prompts; each reader owns unsent text
  in a portable, revisioned scope; recovery never resends.
- **Implemented:** reader scope `ses_x@margarita`, worker-issued revisions,
  `decide_recovery` on open, operation-keyed submission records, settle on
  acceptance, recover on rejection/unknown, and changed-composer protection.
- **Positive tests:** `reader_scope_is_qualified_and_distinct_from_desktop`,
  `records_keep_revision_identity_without_storing_attachment_bytes`,
  `recovery_restores_unsent_text_but_never_resends_an_unconfirmed_prompt`.
- **Negative tests:** `recovery_leaves_composer_untouched_when_it_changed_during_the_read`
  and the awaiting/confirmed branches of the recovery test.
- **Commit:** `a3ffa8d`

## TASK 18 (partial) — Input precedence

- **Base → new SHA:** `bb33a32` → `a3be559`
- **Files:** `margarita/src/app.rs`
- **Implemented:** the queue overlay now owns its keys before global shortcuts,
  so F1 Help can no longer replace an open queue. Full modal-geometry and
  precedence-matrix tests remain open.
- **Commit:** `a3be559`

## TASK 21 (partial) — Bounded source lookup

- **Base → new SHA:** `a3be559` → `e7216fd`
- **Files:** `margarita/src/transcript.rs`
- **Contract:** remove the reverse scan of all loaded items per visible row per
  frame; keep lookups valid across snapshot replacement.
- **Implemented:** one identity-index rebuild per canonical snapshot, cleared
  on navigation; `source_item()` and `content_text()` are hash lookups.
- **Test:** `source_index_tracks_the_canonical_snapshot_without_stale_items`.
- **Commit:** `e7216fd`

## TASK 16 (partial) — Honest queue affordances

- **Base → new SHA:** `e7216fd` → `bd709a7`
- **Files:** `margarita/src/app/draw.rs`
- **Implemented:** the queued strip now names `/queue inspect`, `s send now`
  (the queue route sets the selected item's delivery to `steer`), and `x cancel`,
  instead of claiming F6 flushes the queue when it only steers composer text.
- **Test:** `queued_hint_names_only_bindings_that_act_on_the_inbox`.
- **Commit:** `bd709a7`

## TASK 00 (partial) — Baseline size matrix

- **Base → new SHA:** `bd709a7` → `cc6e294`
- **Files:** `margarita/src/app/draw.rs`
- **Implemented:** `TestBackend` capture at 40x12, 60x18, 80x24, 100x30,
  120x35 and 160x48 with exact geometry and single-footer-row assertions.
- **Test:** `baseline_captures_cover_the_target_size_matrix`.
- **Commit:** `cc6e294`

## TASK 10 (partial) — One diff renderer for Changes

- **Base → new SHA:** `cc6e294` → `7ad01a6`
- **Files:** new `margarita/src/diff_view.rs`, `main.rs`, `transcript.rs`,
  `changes.rs`
- **Contract:** one shared diff-cell engine for inline previews and the full
  Changes reviewer; no second bright-color parser; no unbounded lines.
- **Implemented:** shared palette, patch-line classification, display-cell clip
  and full-row padding. The Changes panel's separate `patch_line()` parser is
  gone; both surfaces now paint bounded, fully covered rows.
- **Tests:** `patch_lines_classify_by_their_diff_role`,
  `a_long_line_fills_exactly_its_allocation_on_one_row`, plus the existing
  inline-diff geometry tests.
- **Commit:** `7ad01a6`

---

## Workstream B — functional deficiencies (2026-12-09)

Implements `docs/margarita-implementation-package/B-margarita-functional.md`
on Linux with Rust 1.98.1. One commit per task; see each commit message.

| Task | Status |
|---|---|
| B0 | Done — `measure_key_latency_with_storage` added; Linux baseline recorded (storage p50 ~50 µs); Linux waiver lines replaced, physical-terminal waiver kept until B9; CI skipped (ask-first rule, not added unasked). |
| B1 | Done — debounced background draft saves (`draft_saves`, `Completion::DraftSaved`, flush-time revisions); tests `typing_does_not_wait_for_storage`, `a_submit_is_never_resurrected_by_a_late_draft_save`, `exit_flushes_pending_drafts`; storage key p95 now within 2× of no-storage. |
| B2 | Done — pastes over 10,000 chars collapse to [Pasted text #N · M chars]; expand_pastes on submit, expanded text stored, restored drafts re-collapse; tests a_large_paste_shows_a_placeholder_and_submits_the_full_text, expand_pastes_keeps_unknown_placeholders_literal. |
| B3 | Done — Moved mouse events neither call app.mouse nor redraw (event_needs_draw helper); Drag/wheel/Resize/keys/updates/effects still redraw; test mouse_motion_does_not_need_a_redraw. |
| B4 | Done — src/log.rs (1 MB cap, one rotation, errors ignored), panic hook chains ratatui restore hook, App::task_failed keeps UI alive with margarita.log notice, loop-exit reasons logged; tests a_panicking_task_sets_a_notice_instead_of_exiting, log::tests::*. Manual panic terminal-restore hand check pending owner verification. |
| B5 | Done — both Closed update arms log and return "the client service stopped unexpectedly" via service_stopped_error (main prints it after TerminalGuard drops); stdin-end stays a normal exit; test a_closed_update_channel_is_reported_not_silent. A live run-loop shutdown test cannot run without a real terminal, so the helper is the testable seam. |
| B6 | Done — begin_open does local work + select_session sync, spawns subscribe/storage reads as Completion::Opened handled in complete_opened (recovery unchanged, late completions for a superseded session dropped); Opening session… notice via opening flag; open() kept as driving wrapper for tests; test opening_a_then_b_quickly_ignores_the_late_completion. |
| B7 | Done — row_style uses source_index via source_item instead of reverse-scanning all loaded items; tests row_style_uses_the_index_for_a_user_row (5,000 items) and ignored measure_paint_with_many_loaded_items (69.6us release paint). |
| B8 | Done — one long-lived arboard::Clipboard in OnceLock<Mutex<>>, SSH sessions (no DISPLAY/WAYLAND_DISPLAY on Linux) go straight to OSC 52, tmux passthrough wrapping, wayland-data-control feature enabled and dependency_boundary passes; tests tmux_wrapping_doubles_escapes_and_wraps_the_sequence, an_ssh_session_without_a_display_skips_the_desktop_clipboard. Manual X11/Wayland/SSH copy checks pending owner verification. |
| B9 | Done (code/tests) — DISAMBIGUATE_ESCAPE_CODES pushed when supported and popped in TerminalGuard Drop; Ctrl+J and backslash+Enter newline fallbacks; hint updated; BUILD tmux note; test ctrl_j_and_backslash_enter_insert_newlines. Physical terminal matrix pending owner verification (see verification doc). |
| B10 | Done — composer_lines/ComposerLayout moved to editor.rs (pub(crate)), composer_width recorded per frame, Editor::move_vertical + set_cursor added, plain Up/Down move within the draft before history/jobs fall-through; tests editor move_vertical (wrapped, explicit, CJK, ends) and up_moves_within_the_draft_before_recalling_history. |
| B11 | Done — Editor word/kill methods via split_word_bound_indices; Ctrl+A/E/K/U/W, Alt+Backspace, Ctrl+Backspace, Alt+D, Ctrl+Delete, Alt+B/F, Ctrl+Left/Right bound before the plain-char arm (verified unused); tests word_motion_and_kills_follow_word_boundaries, readline_keys_edit_and_move_by_word; BUILD key table updated. |
| B12 | Done — Space removed from the empty-draft toggle arm (Enter alone toggles); character insertion already clears transcript focus; BUILD hint updated; tests space_is_never_swallowed_by_a_focused_group beside the unchanged keyboard_focus_selects_and_discloses_groups. |
| B13 | Done — esc_armed (800 ms) after busy/parent cases: first Esc arms with Esc again to clear the draft notice, second clears via edit(); any other key disarms (key() + disarm_exit); completion-menu Esc still consumed first; tests double_esc_clears_the_draft_within_the_window and the unchanged escape_closes_search... busy test. |
| B14 | Done (code/tests) — ? on empty draft opens Help, /requests alias before classification (like /review), Ctrl+B backgrounds like Shift+F12; F-keys kept; hints show non-F-key forms first; BUILD documents tmux double-Ctrl+B. Test question_help_requests_alias_and_ctrl_b_bindings. Manual terminal matrix pending owner verification. |
| B15 | Done — PermissionScreen with PermissionChoice rows built from request.decisions (Once/Always with save patterns/Reject only); arrows/Enter/letters/1-3/PgUp/PgDn/Esc keys; scrolling body with always-visible choices; permission_fits gate removed; stale check kept; tests permission_choices_follow_the_requests_decisions, a_long_permission_can_be_answered_at_tiny_sizes; refusing/f4/pending-draft tests pass unchanged. |
| B16 | Done — Item.cursor/selectable (mention caret after token, slash after insert), Editor::set_cursor snaps to grapheme boundary, 120 ms debounced mention lookups aborting the previous task (relies on B4 cancellation), MentionFiles carries Result with Searching files…/File search failed rows; tests accepting_a_mention_mid_draft_keeps_the_caret_after_the_token, a_failed_mention_lookup_shows_a_failure_row. |
| B17 | Done — src/help.rs generates rows from LocalCommand::ALL + server commands (completion filter) + syntax rows + static key table incl. B9/B11/B13/B14; Help renders them two-column with clamped Up/Down/PgUp/PgDn scrolling; tests help::tests::every_local_command_appears_in_the_help_rows, help_scrolls_and_lists_generated_rows. |
| B18 | Done — throbber facts kept (same start/seed) through TURN_IDLE_GRACE idle gaps and dropped after; activity_redraw keeps waking in grace; notice row reserved whenever the conversation area is at least 8 rows (empty row painted otherwise); test notice_and_idle_grace_do_not_move_the_transcript. Size-matrix expectations unchanged. |
| B19 | Done — single-entry StreamPrefix cache (id/width/detailed/prefix_len/hash) for AssistantText over 2 KB: stable split after last blank-line separator outside fences, indent-aware backoff, tail rendered with continuation indent and shifted starts; tests streaming_increments_match_rendering_the_whole_message_at_once, a_fence_is_never_cut_by_the_stream_split, ignored measure_streaming_delta_time_stays_flat (first 24.3us, last 60ns over 293 deltas). |
| B20 | Done — Notice { text, tone: Tone::{Info,Error} } replaces the bare String; notice_info/notice_error at every set site (Error for Err/last_error/refusal outcomes, Info otherwise), keyword-matching removed from render_notice (tone picks ERROR vs DIM), error lifetime kept; "unrecognized server event" skipped in retire_notice until A2 (removal in the later pin-bump commit); Completion::Notice/Queue/OlderLoaded/Plan carry Notice so async failures keep their tone; EXIT_HINT compares notice.text; tests notice_tone_decides_the_colour_not_the_words, an_unrecognized_event_error_is_not_shown_as_a_notice. Suite: 227 unit + 4 corpus + 2 boundary + 3 print. |

## Rewrite cleanup after the plan tasks

Work from `02a60a5` to `121e212`, outside the numbered task format. The commit
messages hold the detail.

- Transcript: reference-style tool folding, diffs, shells and notices; keyboard
  selection and disclosure; click to expand; pinned prompt while reading
  history; new-rows pill; session header (`7a6c99b`, `e952750`, `54a9611`,
  `6d77a9e`, `142e351`, `25be572`).
- Stability: synchronized frames, scroll fixes, painted prompt cursor, steady
  throbber wording, wheel scrolling (`6de5361`, `ae62187`, `b1a4695`,
  `a5954fa`, `af15a21`).
- Input: double Ctrl+C to exit, slash and `@` completion, mouse selection and
  clipboard (`c672572`, `6b68f58`, `0345189`, `998f7d2`).
- Sessions and models: blank new session at launch, deferred model changes,
  agent and model choice before a session exists, folded variants (`bc55563`,
  `9097293`, `980302f`, `121e212`).
- Jobs and goals: running shells and subagents panel, shell kill, goal badge
  (`a3af421`, `5e331fa`).
- Core changes: `shell.remove` transport and the `RemoveShell` runtime command
  (`0c43c19`, `c851eb6`).

Verified on 2026-11-29 at `121e212` with the `x86_64-pc-windows-gnu` target:
format and Clippy clean; 91 unit, 4 corpus and 2 print tests passed. These
changes have had little testing against a live service.

Awaiting the user's confirmation of the UI: variant rows and their picker hint,
`@` list rows, the new-session agent and model in the overview footer, the
running shells and subagents panel, and the subagent "esc return" line.

## Shared-core repair pass (2026-12-04)

The `repair/shared-core` lane links this workspace to `../core` and adds Codex
beside OpenCode. It is recorded separately from the earlier UI milestones.

| Task | Status | Evidence and remaining work |
|---|---|---|
| T1 startup, CLI, sessions | Done | Saved profiles (`--profile`, `--harness`, `--pair`, `--unpair`), exact cwd/model/effort and one initial prompt; mixed-harness reconnect test. Live OpenCode pairing and a live Codex profile connection were verified. Linux build and tests were verified 2026-12-09 on Fedora with Rust 1.98.1 ([opencode-verification.md](opencode-verification.md)); the physical-terminal matrix is still pending B9 hand verification. Remaining Codex setup edges are listed in the verification notes. |
| T2 request inbox | Done | `requests.rs` owns presentation only; F4 lists dismissed, child and location requests; exact tickets; dismissal distinct from cancel. |
| T3 admission and queue | Done | One projection for the server inbox and Codex local queue, authority-scoped identities, atomic recall, pause/unknown labels. |
| T4 goals, controls | Done as fake-verified | Native `/goal` actions, read-only `/status` policy, pending next-turn model, unsupported picker refusals, native review picker. Live Codex goal/review rows are blocked by the disposable `%TEMP%` helper-binary restriction; live goal/review transitions remain unverified. The manual small-screen pass is waived in favor of the small-terminal render tests. |
| T5 transcript, children, jobs | Done | Bounded row cache with a long-transcript resize test, child progress in `/status`, job controls, corpus replay. The physical-terminal check is waived; authorized ConPTY runs exercised the transcript at 30x100. |
| T6 changes, usage, context | Partial, live rewinds passed | Staged OpenCode rewind, history-only turn removal warning, usage windows with unknown fields named, MCP inventory and failure text, export/copy parity. Live receipts: an OpenCode staged rewind restored the exact tracked blob, and a Codex history rollback removed the selected turn while the earlier transcript remained and the tree stayed clean. Usage windows, context and MCP inventory remain fake-verified. |
| T7 controller decomposition | Done | `app/shell/input.rs` is the router; `app/shell.rs` the shell; `app/shell/operations.rs` effect mapping; the map is in [controller-responsibilities.md](controller-responsibilities.md). |
| T8 acceptance | Partial — live blockers found | Format, Clippy, 193 unit + 4 corpus + 3 print tests (debug and release), release build, benchmark and binary receipt pass. Live OpenCode 2.4.3 pairing/print/staged rewind and live Codex `gpt-6-luna` prompts/history rollback are recorded. Live M4 attempts also exposed an OpenCode streaming decode rejection and a Codex `%TEMP%` helper-binary block; queue/steer, goals and review are not live passes. Linux, physical Windows and the rest of M4 are recorded waivers or blockers. |

The full evidence, revisions, binary hash and unverified list are in
[opencode-verification.md](opencode-verification.md). The shared-core gaps that
were not filled locally (side-question spelling, configured-skill inventory,
goal refresh revision) are named in [opencode-parity.md](opencode-parity.md).


## C-series UI work (implementation package)

The C rows implement `docs/margarita-implementation-package/`. The suite
counts in each row are cumulative.

| Task | Status |
|---|---|
| C1-00 | Done — contract item 6 in docs/marg-rs-ui-migration-plan.md replaced verbatim with the C1 spec text (TUI interface report as visual reference; orbit throbber ◜◝◞◟ stays; no ▶▶; model+cost stay in footer; cat/greetings/verbs stay; Windows+Linux only). README Documents gained an Implementation package row pointing at docs/margarita-implementation-package/. The report files (01-ui-recreation-spec.md, 02-ui-behaviour-and-interactions.md) are not in this checkout and docs/reference/ does not exist locally, so they are referenced by name only. Baseline suite: 227 unit + 4 corpus + 2 boundary + 3 print, all passing before C1 edits. |
| C1-01 | Done — src/theme.rs rewritten to the 28 exact spec roles (TEXT..CODE); every colour literal outside #[cfg(test)] replaced per the spec mapping (DarkGray/Gray/MUTED->DIM, Rgb(89,89,89)/prompt border->SUBTLE, Cyan running work->BACKGROUND_WORK, Cyan titles/borders->PERMISSION, Yellow selection->SELECTION, Yellow stale/caution->WARNING, Green->SUCCESS, Red->ERROR, Blue/Rgb(90,169,230) links->SELECTION, Rgb(88,174,227) footer agent->AGENT, White->TEXT_STRONG, black selection fg->INVERSE_TEXT, queued bg->PILL_BG, pill->PILL_FG/PILL_BG, goal badge->GOAL, project badges->GOAL, transcription Change row->DIFF_ADDED_MARK). diff_view::style now builds from DIFF_* roles and is called by transcript blocks.rs (expanded rows) and changes.rs (patch_line); blocks non-expanded rows use DIFF_ADDED_MARK/DIFF_REMOVED_MARK. tests/theme_literals.rs added (strips #[cfg(test)] mod tests per file). DIFF_ADDED_WORD/DIFF_REMOVED_WORD kept as documented spec roles with #[allow(dead_code)] (word-level emphasis is a later spec role). Colour-asserting tests updated to role constants (inline_diff_uses_full_width_add_remove_backgrounds). No layout/text/glyph change: before/after 80x24+120x35 dumps identical. Capture: docs/ui-captures/C1-01.txt — OWNER PICK: USER_BG #5a5a5a (shipped) vs measured #7a7a7a. Suite: 227 unit + 4 corpus + 2 boundary + 3 print + 1 theme_literals. |
| C1-02 | Done — COLOR_MODE OnceLock + pure detect_color_mode(env map): NO_COLOR non-empty -> Reset; tmux -> 256 unless MARGARITA_TRUECOLOR=1; COLORTERM truecolor/24bit, WT_SESSION present, TERM_PROGRAM WezTerm/iTerm.app/vscode -> RGB; else 256. nearest_256/downsample: 6x6x6 cube + 24 grey ramp by squared distance (#000000->16, #ffffff->231, #808080->244, non-RGB untouched). Buffer pass once per frame in app::draw after render + selection highlight (fg/bg/underline_color), before last_frame clone. Tests: env matrix + known colours. Captures: docs/ui-captures/C1-02.txt (text identical). Suite: 229 unit + 4 + 2 + 3 + 1. |
| C1-03 | Done — src/ui.rs with truncate_end/start/middle (unicode_width cells, ellipsis rules for widths 0/1/2, wide chars never split), rule, byline (" · " DIM join), Row/list_row (❯ prefix, SELECTION+bold selected label, DIM detail, all-DIM disabled), centred_window, key_value, Ratchet. jobs::truncate and footer::truncate deleted; callers use ui::truncate_end (footer tests pass unchanged). transcript::clip left for C2. Unused-yet primitives carry item-level #[allow(dead_code)] until C1-05/C1-06 consume them. Captures: docs/ui-captures/C1-03.txt (text identical). Suite: 238 unit + 4 + 2 + 3 + 1. |
| C1-04 | Done — src/app/layout.rs: pure conversation_layout per spec (transcript min 2, notice 1/0, queued min(want,H/4) and 0 when H<=6, composer cap max(3,H/2-5)+2 rules, footer 1, agents <=H/4 below footer; overlay mode zeroes all but transcript+overlay at overlay top; shrink agents>queued>notice>composer>1). render_conversation paints into the returned rects (completion menu still from composer.y); render_base still owns the footer row, so layout height = body+1. Old inline cap was H/4 — spec cap differs for long drafts (listed in capture). Table tests: 6 matrix sizes x open/closed x 1/20-row drafts + clamp/shrink/agents/empty/offset. Captures: docs/ui-captures/C1-04.txt (baseline text identical). Suite: 247 unit + 4 + 2 + 3 + 1. |
| C1-05 | Done — src/app/overlay.rs OverlayContent + paint_overlay (Clear, PERMISSION ▔ rule, title, body inset 2, hints last row; total 5+body passed to conversation_layout, clamped body scrolls own offset). Help moved onto slot (help::rows, clamped help_scroll, keys unchanged, Esc via close_overlay/open_help). Mouse rect-tested via overlay_area (inside→overlay/help wheel, transcript wheel scrolls, clicks ignored). Tests 80x24/40x12 exact rows. Captures docs/ui-captures/C1-05.txt. Suite 251+4+2+3+1. |
| C1-06 | Done — every menu/dialog moved onto the bottom overlay slot, one commit per route in spec order (Usage, Status, Catalog, History, Plan, Rewind, Review, Queue, Requests, Question, Permission, Jobs, Search, Export); old modal/full-screen paint deleted per route, key handling unchanged (Permission/Jobs slot-only, restyle C3-08/C3-07). Final commit deletes MARGARITA title bar + per-route hint table; Route::Overview stays full-screen. Captures docs/ui-captures/C1-06-*.txt (80x24+120x35 each). Suite 251 unit + 4 + 2 + 3 + 1. |
| C2-01 | Done — user prompt strip: marker `❯ ` -> `> ` in content_lines (composer ❯ untouched, C3-01); USER_FG on full-width USER_BG via row_style/Paragraph unchanged; blank separator stays unstyled; prompts over 10,000 chars show first/last 2,500 chars with one DIM `… +N lines …` line (cut_long_prompt; copy of a cut prompt is cut). Tests: strip chevron + every cell USER_BG + blank row no bg at 80x24/40, sticky-prompt expectation updated, 20,000-char cut marker. Captures docs/ui-captures/C2-01.txt (80x24+120x35). Suite: 254 unit + 4 + 2 + 3 + 1 (C3's in-progress draw.rs/editor.rs excluded from this commit). |
| C3-01 | Done — composer: both rules via ui::rule (SUBTLE; SHELL in bash mode), session title cut into top rule right end in DIM (skipped <30 cols), ❯ TEXT bold (DIM while running; '!' SHELL in bash), placeholder removed (empty+queued shows 'press ↑ to edit queued messages'), ComposerLayout.row_starts added, known /name and @tokens highlighted SELECTION; caret viewport unchanged (cap max(3,H/2-5) via C1-04). Overview keeps its placeholder. Tests 80x24 title/indicator/highlight/bash/7-row cap. Captures docs/ui-captures/C3-01.txt. |
| C2-02 | Done — markdown details (src/transcript/markdown.rs): ENABLE_STRIKETHROUGH removed (tilde is text), links SELECTION without underline, inline code PERMISSION (fenced keeps CODE), H1 bold+italic+underlined / H2-6 bold via HeadingLevel, blockquote `│ ` in DIM with italic text, hr `───` in DIM. Tests: tilde/link/inline-code/heading/blockquote/hr style assertions + TestBackend prose dump. Captures docs/ui-captures/C2-02.txt. Suite: 264 unit + 4 + 2 + 3 + 1. |
| C3-02 | Done — footer: Tokens segment/role removed (tokens to /usage), right side from interruptible/shells/agents (esc to interrupt DIM, counts BACKGROUND_WORK, ↓ to manage DIM) via footer::footer_right (drop manage then interruptible, keep counts; right-aligned last-1), FooterAction::Jobs opens background overlay, agent AGENT first plain text, no ▶▶. Updated token-asserting footer tests per spec. Captures docs/ui-captures/C3-02.txt. |
| C3-03 | Done — notice row: goal badge GOAL when badge_active (goal::badge_active) else DIM, notice tones unchanged, notice truncated (ui::truncate_end) to width-badge so badge never truncates, Viewing notice suppressed only when agent list visible (agent_list_visible preview, full list C3-04). Tests colour/truncation. Captures docs/ui-captures/C3-03.txt. |
| C2-03 | Done — tool rows `● Name(args)` (src/transcript/blocks.rs split_label + title_spans): first-line label split into name/arguments/counts, dot SUCCESS/ERROR or blink DIM/TEXT by `(now_ms/600)%2` (DIM under reduced motion, read from MARGARITA_REDUCED_MOTION in TranscriptView), bold TEXT_STRONG name, TEXT args truncated with ui::truncate_end, DIM `  counts`; Write/Update diff titles kept; expanded-group children use the same line prefixed `   ●`. Tests: split_label prefixes/odd input, span colours/bold/counts, 40-col fit; transcript + corpus expectations updated (Search(p04), Shell(make), Agent(reviewer); corpus digest refreshed). Captures docs/ui-captures/C2-03.txt. Suite: 274 unit + 4 + 2 + 3 + 1. |
| C3-04 | Done — agent list below footer: AgentRowData from root+running subagent jobs (cap5+overflow DIM), snapshot title/tokens.output/busy_ms vs server_now_ms elapsed (jobs::elapsed_label), child_activity label; rows ●/○ main in TEXT_STRONG bold/DIM, child title 24 padded, activity DIM (dropped <60, tokens <45, tokens omitted at 0); layout agent_rows via conversation_layout; agent_hits clicked before transcript (click now async, open on mouse-up no-drag via existing rule), AgentTarget::Main/Child; open_child_session refactor (open_child delegates); ↓ on empty draft focuses (agent_focus, ❯ SELECTION), ↑/↓/Enter/Esc/x stop via can_stop_child path; watch_children(root) on/off in refresh sync_child_watch; render_panel deleted; waiting slot: waiting_children_facts keeps orbit live when root idle+children run — DEVIATION: exact 'Waiting for N…' wording needs throbber::Facts.label_override in src/throbber.rs (C2 file, not edited per ownership). Captures docs/ui-captures/C3-04.txt. |
| C2-04 | Done — tool results: COMPACT_OUTPUT_ROWS 12->3, preview rewritten with `  ⎿  ` gutter and five-space continuations (h==1 shows one more line with no note; Compact note `… +N lines (ctrl+o to expand)`, Detailed `… +N lines`; failures keep the tail with `… +N earlier lines` above), diff summary `  ⎿  Added N lines, removed M lines` with bold numbers, server-truncation warning on the ⎿ gutter, live group sub-rows keep `└`. Interrupted markers paint `  ⎿  ` + text (DIM/ERROR) in content_lines; corpus `interrupted-work` Compact expectation now contains the marker (fixture carries A7 `marker: "Interrupted"`, test_support maps it) and defects.md P2 row closed. Tests: 3-line, one-hidden, detailed note, failure tail, compact marker paint. Captures docs/ui-captures/C2-04.txt. Suite: 279 unit + 4 + 2 + 3 + 1. |
| C2-05 | Done — activity summaries: phrase() returns Phrase{verb,count,noun} with running/done verb tables (Reading/Read, Searching for/Searched for, Editing/Edited, Running/Ran, Fetching/Fetched, Delegating/Delegated, Calling/Called); a running group uses present tense for every phrase with one trailing `…`; summary line built as spans (leading `   `, DIM verb, bold TEXT_STRONG count, DIM noun, `", "` joins, later verbs lowercased). Tests: done-tense string unchanged, running `Running 2 shell commands, reading 1 file…` with bold-count spans; corpus/compact expectations updated to present tense. Captures docs/ui-captures/C2-05.txt. Suite: 280 unit + 4 + 2 + 3 + 1. |
| C2-06 | Done — diffs: one painter in src/diff_view.rs (`DiffRow` + `paint`): numbered gutter (right-aligned number, two spaces, marker, space; new_line for add/context, old_line for remove) only when DiffPreview.numbered, otherwise two-space gutter; full-width DIFF_ADDED_BG/DIFF_REMOVED_BG with DIFF_*_MARK numbers/markers and TEXT text; wrapping repeats the marker and blanks the number, every row padded to width; header lines skipped except later `@@` as DIM `   ...`. Word highlights in diff_body pair equal-length remove/add runs via LCS on split_word_bound_indices, skipped over 40% changed bytes or 200 words, bg DIFF_*_WORD. Budgets count painted rows. src/changes.rs uses the same painter numbered from @@ headers. Task 09 clip rule superseded by owner wrapping decision (defects.md Notes); corpus expectations updated to gutter form, digest refreshed. Tests: painter numbered/unnumbered/wrap-at-40/word-bg, word-pair 0.4 + 200-word cap. Captures docs/ui-captures/C2-06.txt (40/80/120, numbered + unnumbered). Suite: 287 unit + 4 + 2 + 3 + 1. |
| C2-07 | Done — live-turn line (orbit frames/cadence unchanged): verbs capitalised in label_text; throbber::Facts gains `stall` (stall_weight: 0 to 3 s, linear to 1000 over 2 s, reduced-motion jumps; smooth_stall 10%/frame) and done_label (`Done in {elapsed} · {12h clock}`, Interrupted/Failed variants, Phase dead_code removed). App: server_clock from snapshot.server_now_ms each refresh, last_progress on changed/usage-change/turn-start, painted_stall smoothing; turn start from SessionSummary.busy_ms via the server clock (local fallback, clamped ≥0); output_tokens from active.usage.current_turn (None stays None); done_line kept after grace expiry (last_execution selects wording) until next turn/session. Transcript: blend_accent generalised to blend(from,to,weight); glyph/label blend shimmer→ERROR by stall; done line paints DIM. Tests: capitalisation, tokens present/absent, stall weights 2/3/4/5/6 s + smoothing, done-label formats, grace test now asserts the Completed done line in the same slot. Captures docs/ui-captures/C2-07.txt (fresh accent vs stalled ERROR vs done DIM at 80x24+120x35). Suite: 289 unit + 4 + 2 + 3 + 1. |
| C2-08 | Done — new-content pill: counts Content rows whose source is AssistantText/UserText (messages_when_left replaces rows_when_left); shows whenever follow_tail is false with text ` N new message(s) (ctrl+End) ↓ ` or ` Jump to bottom (ctrl+End) ↓ `, centred PILL_FG/PILL_BG with Clear under it; pill_at/click unchanged. Tests: jump-to-bottom with nothing new, tool rows do not count, two new assistant messages count, tail shows no pill; header/wheel test expectations updated. Captures docs/ui-captures/C2-08.txt. Suite: 290 unit + 4 + 2 + 3 + 1. |
| C2-09 | Done — running shells: TranscriptView.running_seen (first-seen Running per child, pruned when gone; passed via blocks::Context) drives live tails: after 2 s a running tool-call shell (group live row or standalone) shows the last 5 non-empty body lines (`      ` prefix, DIM), `+N lines · {elapsed}` (or `~N lines` when truncated; `Running… {elapsed}` when empty) and `(ctrl+b to run in background)`; BACKGROUND_HINT_AFTER 10 s -> 2 s and the Shift+F12 line is gone. Finished standalone shells keep the C2-04 3-line preview. Shell entries: `!` in SHELL, space, command in TEXT on SHELL_BG plus one pad space (row not filled), status on the `⎿` gutter with retained size appended (` · {size}` B/KB/MB one decimal, from ShellOutputView.size via TranscriptView::apply), budgets unchanged. Tests: tail after 2 s / none before, empty-body elapsed, title colours, size formatting; shell layout + hint boundary tests updated. Captures docs/ui-captures/C2-09.txt. Suite: 293 unit + 4 + 2 + 3 + 1. |
| C2-10 | Done — subagent groups: fold collects consecutive Delegate children (Compact only) into Node::Agents (a single delegate stays Node::Tool); agents_block paints `● Running N agents…` / `N agents finished` (+` · M failed`) bold TEXT_STRONG with the dot blinking/SUCCESS/ERROR by group state, tree rows `├─/└─ subject   status` (subject from split_label, truncated; failed in ERROR), Hit::Group(first) expands into individual `   ● Delegate(subject)` rows. A single completed delegate gets `  ⎿  Done`. Delegate detection accepts classify==Delegate or a `delegate` tool name. Tests: 3 agents + failure header/tree, finished-with-failure count, single delegate row + Done, expansion on toggle. Captures docs/ui-captures/C2-10.txt. Suite: 297 unit + 4 + 2 + 3 + 1. |
| C2-11 | Done — session header: new zoom layout in src/welcome.rs (cat in ACCENT, 7-cell column + two spaces; bold TEXT_STRONG greeting, bold TEXT_STRONG `margarita vX.Y.Z`, DIM detail via truncate_end, DIM directory via truncate_start, blank row last); hint column (HINTS/HINT_WIDTH/wide branch) removed; cat and greeting pools unchanged. App caches `(greeting, detail, directory, width)` + lines in welcome_cache (welcome_rebuilds cfg(test) counter). Tests: header layout at 40/120 + truncation rules, two identical frames do not rebuild, conversation/overview region tests updated to the new rows. Captures docs/ui-captures/C2-11.txt (40 + 120). Suite: 298 unit + 4 + 2 + 3 + 1. |
| C3-05 | Done — slash menu: completion::items case-insensitive ranked (name-starts > name-contains > desc-contains; local before server, then name), label_match/detail_match ranges; VISIBLE=5, ui::centred_window, ↑/↓ N more rows in DIM taking slots, label column = longest of ALL items +3 capped 40% width; selected SELECTION bold, matched bold both columns (completion_row); arg hint '/name ' for local commands in composer (no menu, built C3-01, verified). Also closes C3-04 deviation: throbber::Facts.label_override added (additive; C2 complete) + waiting wording. Captures docs/ui-captures/C3-05.txt. |
| C3-06 | Done — @ menu: glyph labels ('*' agents, '+' files/folders, folders display trailing '/'), empty detail, Item.is_path + completion_row ui::truncate_middle(label_width-2) keeps filename; same centred window/selection as C3-05; Searching/failure rows unchanged; insert unchanged (B16). Updated a_typed_reference labels to glyph form. Captures docs/ui-captures/C3-06.txt. |
| C3-07 | Done — background work overlay: OverlayContent via jobs_overlay_lines, title 'Background work', subtitle '{N} running · {freshness_label}'; list ui::list_row glyph+title, detail kind·status, shells>agents>others running-first (stable sort in JobsView::update keeps selection-follows-identity); detail pane title/Command-or-desc DIM, shells last-10 in exactly-12-row padded box (scroll_output), agents status/elapsed/tokens summary; glyph table status_glyph_and_style (▶ BACKGROUND_WORK, ✓ SUCCESS, ✗ ERROR/WARNING, • DIM) replacing status_glyph/job_status_style; Enter detail/open-child, Esc back-or-close, x stop/kill unchanged, F12/footer counts open it. Captures docs/ui-captures/C3-07.txt. |
| C3-08 | Done — permission dialog restyled on overlay: title PERMISSION bold (overlay chrome), subtitle action ui::truncate_start (+ ' · <child title>' for child sessions), body message/resources TEXT scrollable (PgUp/PgDn via screen.scroll) or transcript diff via diff_view::paint when resource maps to an active diff, options numbered ❯ N. always visible (rows reserved first, blank separator, SELECTION bold selected), hints '↑/↓ to select · enter to confirm · pgup/pgdn to scroll · esc to dismiss'; notice row 'Waiting for permission…' DIM while pending with no overlay; B15 decisions/choices unchanged, no auto-open over typed draft. Tests 80x24+40x12 options-visible. Captures docs/ui-captures/C3-08.txt. |
| C3-09 | Done — help/status/usage final: Help three columns widths 24/35/rest column-major from B17 rows (commands then keys; cell starts 2/26/61 incl. overlay inset at 120), two columns below 80; Status ui::key_value rows key=largest+2 DIM keys, 'MCP servers' TEXT_STRONG bold heading (MCP lines as key_value), 'Diagnostics' heading with snapshot.diagnostics when present; Usage ui::key_value rows (Context/Input/Output/Reasoning/Cache read/Cache write/Cost/Latest step/Current turn/Since compaction/Activity/History + limits) — tokens live here after C3-02, A5 current_turn shown, None shown 'unknown' never 0 (usage_now text '0' only for server-reported zeroes in lifetime fields via number()). Captures docs/ui-captures/C3-09.txt. |

## Remaining-gap ledger (not complete)

| Task | Status | Concrete next action |
|---|---|---|
| 00 | Partial | Size-matrix captures exist; versioned fixture corpus, defect ledger and stored golden buffers under `margarita/tests/` remain. |
| 01 | Not started | Graph assertions and crosswalk; do not touch concurrent `core/` work. |
| 02 | Not started | Typed renderer-neutral presentation contract in shared `core` (needs both consumers). |
| 03 | Partial | Group rendering is reference-style, but the boundary table is not expressed as shared deterministic tests. |
| 05 | Partial | Scroll state/anchor/older-page load exist; sticky prompt is in; cross-mode anchor remains. |
| 06 | Partial | Category formatters landed in C2-02..C2-04; copy actions and an Inspector route remain. |
| 08 | Not started | Shared diff model/hunk provenance changes in `core`. |
| 10 | Partial | One shared diff-cell engine now serves inline and Changes (C2-06, captured at 40/80/120 columns); resize/hunk offsets and mouse navigation remain to verify. |
| 12 | Done | Subagent stop, the delegation presenter and child-tree rendering are in (C2-10, C3-04). |
| 15 | Partial | Composer geometry/editor are tested; `@` completion and the painted caret are in; other attachment kinds remain. |
| 16 | Partial | Queue preview, real `s`/`x` actions and honest hint are wired; typed notices and admission transitions remain. |
| 18 | Partial | Queue overlay precedence fixed; reusable overlay geometry is in (C1-05, C1-06); a full tested input-precedence matrix remains. |
| 20 | Done | Central theme roles (C1-01) and the notice row's tone, truncation and goal badge (C3-03) are in. |
| 21 | Partial | Indexed source-item lookup is in; instrumentation, layout cache bounds and trace/benchmark harness remain. |
| 22 | Partial | Key map is implemented but not audited/documented as one matrix; capability probing remains. |
| 23 | Not started | Final adversarial review, dependency proof, benchmark report and user sign-off. |

The user's rule that agents never invent or ship UI without confirmation is
still in force. The changes above only implement behavior already specified in
the plan and keep the existing ASCII cat header and one-transcript /
one-composer / one-footer layout contract.