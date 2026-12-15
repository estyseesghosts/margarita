# Margarita OpenCode completion verification

Recorded 2026-12-03 from `margarita/` on Windows (`win32`).

## Contract

- OpenCode contract pin: `@opencode/protocol` 2.4.3 at
  `4e517ca4987fd57daffef1b47dd16c31c165b114`
  (`core/fixtures/opencode-v2/PIN.json`).
- Sandcat baseline commit: `71ea4ef73397d34ae9decc740cea5df6128b503f`.
- TypeScript Margarita reference: `fe212134632c198b65c69b723a318c6e42823b9b`.

## Shared-core repair pass (2026-12-04)

The `repair/shared-core` branch links Margarita to the shared crates in
`../core` and adds Codex as a registered harness next to OpenCode.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed |
| `cargo test --workspace --locked` | Passed: 193 unit tests, 4 corpus tests, 3 print tests; 2 ignored manual benchmarks |

The pass began fake-verified. The fake OpenCode service exercises startup,
saved-profile selection, mixed-harness reconnect rows, the request inbox, both
queue authorities, native goal routing, the review fallback and status policy
reads. Live disposable OpenCode and Codex receipts were then added; they are
recorded below, with the remaining unverified areas listed explicitly.

Evidence added by this pass: `cli::tests::saved_profiles_and_harness_are_explicit`,
`service::tests::mixed_harness_rows_stay_independent_across_an_opencode_reconnect`,
`requests::tests::*`, `app::tests::f4_lists_a_child_permission_and_dismissal_is_per_instance`,
`queues::tests::*`, `app::tests::busy_enter_queues_and_f6_steers_explicitly`,
`app::tests::native_goal_commands_use_prepared_operations_and_never_admit_a_prompt`,
`app::tests::an_unsupported_native_review_explains_itself`,
`review::tests::*`, `app::tests::a_stale_permission_policy_never_replaces_the_visible_session`,
`rewind::tests::removing_turns_says_files_are_not_changed`,
`usage::tests::usage_windows_keep_unknown_fields_named`,
`changes::tests::an_unavailable_reason_is_shown_and_a_superseded_reply_is_ignored`
and `transcript::tests::a_long_transcript_keeps_a_bounded_cache_and_its_anchor_across_resize`.

The controller map for this branch is in
[controller-responsibilities.md](controller-responsibilities.md).

Release build evidence for the final acceptance run:

| Item | Value |
|---|---|
| Sandcat revision | `be52d74` (shared core `7e7ea80`); docs only changed after this build |
| `cargo build --release --locked` | Passed |
| `cargo test --release --workspace --locked` | Passed: 193 unit, 4 corpus, 3 print; 2 ignored manual benchmarks |
| Binary | `marg-e711ce3c19d729ef.exe` (release test target in `cargo-build\85\...`) |
| `--version` | `marg 0.1.0` |
| SHA-256 | `2bf7e491665ecb23b8eff74808cedf24b607d3733961fe7d7cd4cda8e6bac9ea` |
| Long-session draw | p50 142.2 µs, p95 197.7 µs |
| Composer edit | p50 500 ns, p95 1.2 µs |
| Session switch | first paint 734.1 µs, 20 round trips 84.003 ms, +3,571,712 B |

Later commits changed Margarita docs and the sandcat workspace version only; no
Margarita source changed after this build.

## Required checks

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed |
| `cargo test --workspace --locked` | Passed: 193 unit tests, 4 corpus tests, 3 print tests; 2 ignored manual benchmarks |
| `cargo test --release --workspace --locked` | Passed: 193 unit tests, 4 corpus tests, 3 print tests; 2 ignored manual benchmarks |
| `cargo test --release --bin marg measure_long_session_draw_latency -- --ignored --nocapture` | Passed; release draw/input numbers recorded |
| `cargo test --release --bin marg measure_session_switch_memory_and_operations -- --ignored --nocapture` | Passed; release memory and operation counts recorded |
| `cargo build --release --locked` | Passed; produced `target/release/marg.exe` and `target/release/margarita.exe` |

The release `margarita.exe` from commit `a43ae18` was copied to
`Documents\margarita-2.exe` (SHA-256
`B0EE0043A1E3F294FA7E591A1ADC7549E687733D22B7AA8D1CEDB872B5DF39A2`) and
`--version` printed `marg 0.1.0`.

The tests use the fake OpenCode service and in-memory terminal buffers. No
live service was started, stopped or reconfigured. `MARGARITA_LIVE=1` was not
set because no disposable live fixture was provided.

## Feature evidence

The per-feature status lives in [opencode-parity.md](opencode-parity.md). The
rows added or completed in this pass are fake-verified:

| Area | Test |
|---|---|
| CLI model and positional prompt | `cli::tests::model_and_positional_prompt_are_interactive`, `print.rs` |
| Searchable model/agent picker over the conversation | `catalog::tests::the_query_filters_provider_model_and_variant_case_insensitively`, `app::tests::catalog_popup_keeps_the_conversation_and_restores_it_on_escape` |
| Bounded usage popup | `app::tests::usage_popup_reads_the_subscribed_detail_over_the_conversation`, `usage::tests::*` |
| History, plan, staged rewind and remove-turns | `app::tests::local_history_plan_and_rewind_use_bounded_views_without_prompt_admission` |
| Criteria and plan persistence | `app::tests::criteria_and_plan_are_saved_on_this_device_only` |
| Queue vs steer delivery | `app::tests::busy_enter_queues_and_f6_steers_explicitly` |
| Coalesced catalog reads keep input responsive | `app::tests::delayed_new_catalogs_coalesce_and_keep_keys_responsive` |
| Native goal commands and Escape interrupt | `app::tests::native_goal_commands_use_prepared_operations_and_never_admit_a_prompt`, `app::tests::escape_closes_search_then_interrupts_the_busy_root_without_editing_draft` |
| Compaction acknowledgement and duplicate suppression | `app::tests::compaction_acknowledgement_reports_pending_and_blocks_duplicates`, `app::tests::compaction_lost_acknowledgement_preserves_newer_draft_and_never_retries` |
| New-session target isolation and first-prompt handoff | `app::tests::new_session_reads_follow_the_selected_host_and_restore_its_draft`, `app::tests::changed_initial_draft_never_sends_automatically` |
| Cross-host admission with identical raw IDs | `service::tests::two_server_admission_keeps_identical_session_ids_qualified` |
| Exact modeled initial prompt creates one session and sends once | `app::tests::modeled_initial_prompt_creates_one_session_and_sends_once` |
| Unknown create preserves draft and never retries | `app::tests::unknown_create_with_a_concurrent_creation_opens_none_and_keeps_the_draft`, `app::tests::unknown_create_lands_when_the_reconciled_listing_arrives` |
| Auth failure is actionable without leaking the secret | `service::tests::authentication_failure_is_actionable_and_never_echoes_the_secret` |
| Default registration channel precedes the local fallback | `startup::tests::default_channel_precedes_local_and_local_is_the_fallback` |
| Permission refusal targets the exact request | `app::tests::refusing_a_permission_targets_the_exact_request_without_a_prompt` |
| Form dismissal sends nothing | `app::tests::dismissing_a_form_sends_no_answer_and_keeps_the_composer` |
| Failed shell stop is reported truthfully | `app::tests::a_failed_shell_stop_is_reported_not_claimed_as_killed` |
| Overview filters, stale rows and exact server paths | `session_overview::tests::filters_count_local_remote_active_and_needs_input_rows`, `session_overview::tests::identical_ids_stay_qualified_and_server_paths_keep_their_spelling` |
| Tiny-terminal popups stay bounded with an escape hint | `history::tests::a_tiny_terminal_keeps_the_escape_hint_without_underflowing` and the matching plan, rewind, catalog and usage checks |
| Short final assistant reply is painted | `transcript::tests::a_short_final_assistant_reply_is_painted_without_a_large_delta` |
| Older history prepend keeps the anchored row | `transcript::tests::prepending_older_history_keeps_the_anchored_row` |
| Continue selects the matching host's session | `service::tests::continue_selects_the_most_recent_session_on_the_exact_host` |
| Stale catalog completion is ignored | `app::tests::a_catalog_completion_for_an_old_epoch_is_ignored` |
| Fork completion after newer navigation | `app::tests::a_fork_completion_does_not_open_over_a_newer_navigation` |
| Queue cancel/steer refuses a vanished row | `app::tests::queue_mutation_refuses_a_row_that_is_no_longer_pending` |
| Two pending interactions settle out of order | `app::tests::two_pending_interactions_settle_out_of_order_by_session` |
| Cross-host child is refused instead of opened on the wrong host | `app::tests::a_cross_host_child_is_refused_rather_than_opened_on_the_wrong_host` |
| `/model default` pins and clears through the shared revisioned store | `app::tests::model_default_pins_and_clears_the_confirmed_model`, `model_defaults::tests::*` |
| Pin precedence over inheritance and the server default | `app::tests::a_project_pin_outranks_inheritance_and_the_server_default` |
| Bare `/effort` reuses the bounded model picker | `catalog::tests::bare_effort_unfolds_the_current_model_and_keeps_its_identity`, `app::tests::a_bare_effort_opens_the_existing_picker_on_the_current_model` |
| Confirmed models are remembered per server | `app::tests::confirmed_models_are_remembered_per_server` |
| `/diff turn` names the newest user message | `app::tests::diff_turn_uses_the_newest_user_message_boundary` |
| Saved profiles select exact harnesses before registration | `cli::tests::saved_profiles_and_harness_are_explicit` |
| Mixed harness rows survive an OpenCode reconnect | `service::tests::mixed_harness_rows_stay_independent_across_an_opencode_reconnect` |
| Request inbox reaches a dismissed, child or location request | `requests::tests::pending_lists_inactive_child_and_location_requests`, `app::tests::f4_lists_a_child_permission_and_dismissal_is_per_instance` |
| Two queue authorities share a raw ID without colliding | `queues::tests::a_server_and_local_entry_keep_the_same_raw_id_distinct` |
| Turn removal says files are not changed | `rewind::tests::removing_turns_says_files_are_not_changed` |
| Usage windows keep unknown fields named | `usage::tests::usage_windows_keep_unknown_fields_named` |
| A superseded diff reply cannot replace the scope | `changes::tests::an_unavailable_reason_is_shown_and_a_superseded_reply_is_ignored` |
| Native review has a bounded target picker | `review::tests::*`, `app::tests::an_unsupported_native_review_explains_itself` |
| Long transcript cache is bounded and keeps its anchor | `transcript::tests::a_long_transcript_keeps_a_bounded_cache_and_its_anchor_across_resize` |

Measured responsiveness and its limits are in
[opencode-performance.md](opencode-performance.md).

## Not verified on this host

- Linux build and tests: verified 2026-12-09 on Fedora (kernel 7.3.6) with
  Rust 1.98.1 — `cargo fmt`, Clippy and the full test suite pass (193 unit,
  4 corpus, 2 dependency-boundary, 3 print). Physical-terminal behaviour on
  Linux remains in the B9 manual matrix (Shift+Enter and friends); that waiver
  stays until B9 is verified by hand. The earlier WSL note
  (`Wsl/Service/CreateInstance/MountDisk/ERROR_PATH_NOT_FOUND` for
  `FedoraLinux-44`) described the Windows host at the time and no longer
  applies.
- Live OpenCode goal transitions, compaction refusal, authentication failure
  and remote hosting. These need an operator-supplied disposable service.
- Live Codex goals, review, usage windows, attachments, skills/MCP inventory
  and the local queue. Connection, prompts and history-only rollback were
  exercised against a disposable app-server.
- A multi-file OpenCode staged preview. The disposable receipt restored the one
  tracked blob exactly; it did not compare a multi-file preview.
- Physical Windows console mouse/keyboard interaction and terminal restoration
  after a forced process kill. Authorized scripted PTY runs are recorded, but
  they are not a physical pass. See "Accepted limitations" below.
- The full M4 four-way matrix. Forms, permissions, queue/steer, goals, review,
  jobs, reconnect and soak remain deterministic tests rather than live
  receipts on this host.
- Per-frame allocation counts and long-soak memory behavior; see
  [opencode-performance.md](opencode-performance.md).
- Model pin/recent persistence against a second Margarita process writing an
  unrelated scope. Saved-profile pairing is a startup flag (`--pair`,
  `--unpair`) and its live registration was not re-run.

## Live acceptance runbook

The disposable OpenCode and Codex runs below were performed on 2026-12-04 with
temporary services, trees and profiles. The remaining work is the physical
terminal matrix and the workflow lists that were not exercised.

An operator can reproduce or finish the lane with exactly this:

### Shared setup

- Use a throwaway directory and a throwaway profile database. Never point a
  live run at `%APPDATA%/sandcat` or the user's running OpenCode service.
- Record for each receipt: date, OS and terminal, sandcat revision, shared-core
  revision, binary SHA-256, harness/version, the exact command, and the
  observed output or screenshot path.

```powershell
$env:MARGARITA_PROFILE_DB = "$env:TEMP\margarita-live\profiles.redb"
```

### OpenCode disposable service

1. Start a disposable OpenCode service outside this repository and pair only
   the throwaway profile DB: `marg --pair <disposable-url>`.
2. In a temporary worktree, run `marg --profile <disposable-profile>` and
   complete: one prompt, busy Enter then explicit steer, `/queue` recall,
   `/diff turn`, `/rewind` preview → stage → commit on a real changed file,
   `/goal set` → `pause` → `resume` → `clear`, `/review` on the working tree,
   `/usage`, `/status`, and `/export` to a new path.
3. Save the terminal transcript and the `git status`/file contents before and
   after the staged rewind. The file must change only as previewed.

### Codex disposable app-server

1. Start a disposable Codex app-server with a throwaway `CODEX_HOME` and
   provide a throwaway profile DB containing one Codex profile.
2. Run `marg --harness codex --cwd <temporary-worktree>` and complete: a local
   queue recall, `/goal`, `/review`, `/usage` (real windows), `/status` (MCP
   inventory), and a history-only turn removal after creating an uncommitted
   file change.
3. Record `git status` and the file contents after the removal. The turn must
   disappear while every file remains byte-for-byte unchanged; capture the
   picker warning too.

### Physical terminal matrix

Run the same workflows on Windows and Linux at 40×12, 80×24 and 160×48:
quoted CLI prompt, paste, multiline, Unicode, focus changes, clipboard,
Escape, sleep/reconnect, a long transcript and two mixed servers. Linux
builds/tests are verified (2026-12-09, Rust 1.98.1); the physical Linux
terminal rows, including Shift+Enter support, are recorded in the B9 matrix
and remain pending owner verification.

#### B9 keyboard matrix (pending owner verification)

Recorded 2026-12-09 as code + unit tests only; no physical terminal was
hand-verified by the implementer. Owner to confirm in GNOME Terminal,
Konsole, kitty, WezTerm, Alacritty, tmux and Windows Terminal: Shift+Enter
adds a line where the terminal supports kitty enhancement; Ctrl+J and
trailing-backslash + Enter always add a line. The physical-terminal waiver
above stays until that hand pass is recorded.

## Accepted limitations (2026-12-04)

- **Linux builds and tests are no longer waived.** Verified 2026-12-09 on
  Fedora with Rust 1.98.1 (see above). The physical-terminal matrix on Linux
  is still pending B9 hand verification; that part of the earlier waiver
  stands.
- **The physical Windows keyboard/mouse pass is waived.** Authorized ConPTY
  scripted runs exercised startup, prompts, an OpenCode staged rewind and a
  Codex history rollback, but mouse, clipboard, focus changes and restoration
  after a forced kill were not driven on physical hardware.
- **The full M4 matrix is not live-complete.** Live attempts covered startup,
  prompts, diffs/rewind and history rollback, and exposed an OpenCode streaming
  decode rejection plus a Codex `%TEMP%` helper-binary block. Forms, queue/steer,
  goals, review, jobs, reconnect and soak are not all live receipts.

These are recorded waivers, not passes. The disposable services were authorized
and used. OpenCode ran with temporary data, state and cache directories and a
free public model. Codex ran with a temporary `CODEX_HOME`, a copied login and
only `gpt-6-luna`. No user service, session or configuration was touched.

### Earlier attempts on this host (2026-12-04)

- A throwaway OpenCode 2.4.2 server was started with temporary data, state and
  cache directories and paired successfully with a throwaway
  `MARGARITA_PROFILE_DB`: `Paired http://127.0.0.1:59321/ (OpenCode 2.4.2)`.
  Its `/api/model` returned an empty `data` list. The configured provider is a
  local llama.cpp endpoint at `127.0.0.1:8080`, which was not running, so no
  prompt could be admitted. The throwaway profile and server were removed.
- The external `fake-opencode` server started and printed its URL, but its
  fixture only admits a prompt and never emits a terminal response, so
  `marg --print` waited until it was stopped. It cannot provide a live workflow
  receipt.
- An early Codex attempt could not reach a daemon. A later disposable
  app-server 0.173 with a temporary `CODEX_HOME` connected and produced the
  rollback receipt below.

Only the Linux and physical-terminal checks above remain.

## Live receipt: throwaway OpenCode 2.4.3

One real OpenCode wire receipt was obtained without touching the user's service,
storage or provider credentials:

- Throwaway server: `@opencode/cli@2.4.3` via `npx`, `127.0.0.1:59322`, with
  temporary `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME`, and a
  temporary `MARGARITA_PROFILE_DB`.
- Pairing: `marg --pair http://127.0.0.1:59322 --allow-plaintext` printed
  `Paired http://127.0.0.1:59322/ (OpenCode 2.4.3).`
- Command: `marg --harness opencode --allow-plaintext --cwd <sandcat>
  -m opencode/seaglass-alpha-free --print "Reply with exactly: live 2.4.3 receipt"`.
- Result: `live 2.4.3 receipt`. The turn took longer than the 180 s foreground
  timeout; the background completion printed the exact answer. The server's
  session record showed `outcome: succeeded` with the same assistant text.
- The free model used a public OpenCode inference key; no stored cloud account
  credential was read or used. A local llama.cpp fallback was started for an
  earlier attempt and then stopped.

This is a live OpenCode receipt for pairing, session creation, admission and
the print path. It is **not** a T6 rewind/tree receipt and not a Codex receipt.

### Live T6 rewind and Codex rollback receipts

- **OpenCode staged rewind passed.** In a throwaway git tree, a live
  OpenCode 2.4.3 session changed `notes.txt` from `original contents` to
  `changed by margarita live test` through the free model. The TUI `/rewind`
  preview loaded, `S` reported `Files staged reversibly`, and `C` reported
  `Revert committed`. The file returned to `original contents`, and
  `git hash-object notes.txt` equalled `git rev-parse HEAD:notes.txt`
  (`0ad0579c8da2ba956d3d62e8962fa3739debe65a`).
- **Codex connected with only `gpt-6-luna`.** A throwaway Codex profile attached
  to a temporary `CODEX_HOME` and a disposable app-server daemon. The TUI
  showed `codex/gpt-6-luna · connected`; no other model was selected.
- **Codex first-turn admission failed.** On a brand-new thread the first prompt
  reported `thread … is not materialized yet; thread/turns/list is unavailable`
  and stayed idle. A second prompt in the same TUI was accepted and answered
  (`codex retry again`); resuming that thread by id then showed the transcript.
- **Codex history rollback passed after a Margarita-side gate fix.**
  `/revert` was recognized locally and checked against
  `Feature::HistoryRevert`; the picker warned `History only — files on disk are
  not changed`. With the default newest selection, `Enter` reported
  `Removing the selected turns…` then `Turns removed. Files were not changed.`
  Resuming the same thread showed the earlier prompt and reply still present
  while the selected later turn was gone.
- **Codex files were unchanged by the rollback.** The disposable tree was clean
  before and after (`git status --short` empty); `git hash-object notes.txt`
  equalled `git rev-parse HEAD:notes.txt`
  (`0ad0579c8da2ba956d3d62e8962fa3739debe65a`).
- **First-turn admission still warns.** A brand-new Codex thread still reports
  `thread … is not materialized yet; thread/turns/list is unavailable` on its
  first prompt and keeps that prompt in the draft; the next prompt is admitted.
- **Diagnostic banner observed.** The live Codex TUI briefly showed
  `unrecognized server event`; `core/runtime` sets that text when an adapter
  reports an event it cannot classify. It did not block prompt admission or
  rollback and was not investigated further in this lane.

The disposable tree, profile, copied throwaway login and app-server were
deleted after the run. Sanitized traces:
[OpenCode](live-evidence/2026-12-04-opencode-rewind.txt),
[Codex connection](live-evidence/2026-12-04-codex.txt) and
[Codex rollback](live-evidence/2026-12-04-codex-revert.txt).

### M4 rows attempted (2026-12-04)

- **OpenCode streaming defect.** A long live response painted its final text but
  logged `unrecognized server event` and
  `conversation update rejected: content ordinal 0 has an inconsistent part
  kind`. The rejected update is a shared decode/projection problem; stream
  parity is not claimed.
- **OpenCode queue/steer aborted.** The TUI closed before the second scripted
  key (`Pty is closed` around 22 s); no queue receipt is claimed.
- **Codex goals/review blocked by the disposable environment.** Under `%TEMP%`
  Codex refuses PATH aliases; the model reported `the code-mode host executable
  is missing` and looped without progress. `/goal` text was also observed being
  submitted as an ordinary prompt in a contaminated draft. These rows need a
  `CODEX_HOME` outside the temporary directory or a packaged install with
  working helper binaries.

Trace: [2026-12-04-m4-attempts.txt](live-evidence/2026-12-04-m4-attempts.txt).
These are live blockers, not passes.

## External changes

No file outside `margarita/` was modified by this branch. Margarita depends on
the shared core workspace by path; its dependency set is recorded in
[controller-responsibilities.md](controller-responsibilities.md). Codex and
OpenCode backend crates and the fake server are dev-dependencies only, and
there is no GPUI, desktop or `sandcat` crate dependency. `Cargo.lock` records
the shared crates added by this branch.
