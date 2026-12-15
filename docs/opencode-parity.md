# OpenCode parity matrix

TypeScript paths refer to the original Margarita checkout. Desktop paths are
relative to `sandcat/apps/desktop/src/`. Rust paths are relative to
`margarita/src/`. See the [baseline](opencode-baseline.md) for evidence and
reference revisions. An empty failing-test cell means a failing test has yet
to be recorded for that feature.

## Amaretto

Amaretto is the third harness family. Margarita attaches to a daemon that
is already running and never starts one: a saved Amaretto profile supplies
its socket and working directory, and with `--harness amaretto` and no
saved profile at all Margarita attaches ephemerally to the daemon at its
default socket (`$XDG_RUNTIME_DIR/amaretto/amaretto-daemon.sock`, else
`<state dir>/run/amaretto-daemon.sock`), or refuses while naming the
socket it checked. An ephemeral attachment derives its server identity deterministically from the socket path, so repeat launches against the same daemon reuse one storage file instead of orphaning a fresh database per launch; a saved-profile fallback to the live daemon keeps the saved profile's own identity, so its pins and drafts carry over. The Amaretto backend advertises models, agents,
agent and model selection, commands, MCP, interactions, fork,
compaction, the server inbox, goals, file search, session editing,
diff, rewind, jobs, background tools and shell. Every surface is
gated on that reported list in the ordinary capability-driven way,
with no harness name hard-coded: `/rewind`, F12 and the footer job
counts appear because Rewind and Jobs are advertised, `/revert`
stays hidden because history revert is not, and help carries a
one-line reason for whatever is hidden. Rewind on Amaretto is a
fork-checkpoint operation, never a staged one. Usage limits stay
unadvertised for a plainer reason: the daemon tracks token totals
and no provider rate-limit windows anywhere, so there is no limit
window to report. The queue follows the same rule as everywhere:
the server inbox under `Feature::Inbox`, or a published durable
local queue for a harness without one (the runtime queues locally
exactly `!supports(Feature::Inbox)`), so a prompt sent while busy
on such a harness can land in that local queue and the panel then
appears for what is actually there. Until then, `/queue` says so in
one line. The variant picker and effort keys also stay hidden for
any model with no variants, on every harness. `/status` shows the
reported permission policy as reported, unknown halves included.
Attachment admission is the harness prompt policy inside OpenClient
(Amaretto: 32 MiB, PNG/JPEG/GIF/WebP/PDF); Margarita attaches no local
bytes and invents no limit of its own. `--print` and `--json` remain
OpenCode-only, Amaretto included. The Amaretto fake-daemon tests
(`app::amaretto_defer_tests`, `app::live_tests`) are Unix-only because
the fake daemon binds a Unix socket, so on Windows they compile to zero
tests rather than failing; that gap is recorded here as of the
2026-12-15 audit (finding #77) instead of being left implicit. The
corpus and transcript fixture tests are not Unix-bound and do run on
the Windows target.

| Feature | TypeScript behavior and source | Desktop implementation | Portable contract | Rust path | Failing test ID | Evidence | Intended repair or verification |
|---|---|---|---|---|---|---|---|
| CLI | `src/cli/args.ts` positional prompt and model | GUI launch | `ModelChoice`, `prepare_create_session` | `cli.rs`, `main.rs`, `print.rs` | `cli::tests::model_and_positional_prompt_are_interactive` | Parser, exact print request and interactive modeled create tests pass | Verify quoted arguments on a physical terminal |
| Discovery | `src/cli/target.ts` explicit or saved target | `connection.rs` | `ServiceRegistrationFile`, profiles | `startup.rs`, `service.rs` | `startup::tests::default_channel_precedes_local_and_local_is_the_fallback`, `service::tests::authentication_failure_is_actionable_and_never_echoes_the_secret` | Fake discovery baseline, missing/malformed registration, default-over-local channel priority and auth failure pass; secrets are absent from output | Verify stale registrations and remote discovery live |
| Saved profiles | `src/cli/args.ts`, `src/config/server-profiles.ts` | profile store | `profiles`, `ServiceRegistrationFile` | `cli.rs`, `startup.rs`, `main.rs` | `cli::tests::saved_profiles_and_harness_are_explicit`, `service::tests::mixed_harness_rows_stay_independent_across_an_opencode_reconnect` | `--profile`, `--harness`, `--pair` and `--unpair` select only saved profiles; conflicts fail before registration; a Codex row and an OpenCode row keep independent epochs through an OpenCode reconnect; a saved Amaretto profile wins over daemon discovery, and with none saved `--harness amaretto` attaches ephemerally to the running daemon or names the checked socket (`startup::tests::amaretto_without_a_profile_attaches_to_the_running_daemon`, `startup::tests::a_saved_amaretto_profile_wins_over_daemon_discovery`) | OpenCode pairing and a Codex profile connection verified live; stale/conflicting registration edges remain unverified |
| New, resume, continue | `resolveCliSession` and `createSessionWithPrompt` | `app/composer_workflow.rs` | `prepare_create_session`, `PreparedCreateSession::with_agent`, navigation coordinator | `app.rs`, `app/operations.rs` | `app::tests::modeled_initial_prompt_creates_one_session_and_sends_once`, `app::tests::a_fork_completion_does_not_open_over_a_newer_navigation` | Fake service verifies one session with the requested model/variant and one admitted prompt; two-host isolation, unknown-create draft retention, newer-draft cancellation and a fork that finishes after navigation pass | Verify delayed/rejected admission and confirmed resume live |
| Remote sessions | `src/app/host-session-index.ts` | `connection_surface.rs` | `SessionKey`, `LocationKey`, `session_access` | `session_overview.rs`, `service.rs` | `service::tests::continue_selects_the_most_recent_session_on_the_exact_host`, `session_overview::tests::identical_ids_stay_qualified_and_server_paths_keep_their_spelling` | Identical raw IDs stay qualified across hosts; Windows and POSIX server paths are preserved verbatim; continue selects each host's own session | Verify remote navigation and recovery against a live host |
| Model, agent, variant | Search in `src/ui/overlays.tsx` | `app/command_workflow.rs` | `check_model`, `prepare_switch_model`, `prepare_switch_agent`, `model_choice::write_pin` | `catalog.rs`, `app/operations.rs`, `model_defaults.rs` | `catalog::tests::the_query_filters_provider_model_and_variant_case_insensitively`, `app::tests::model_default_pins_and_clears_the_confirmed_model`, `app::tests::a_bare_effort_opens_the_existing_picker_on_the_current_model`, `app::tests::a_project_pin_outranks_inheritance_and_the_server_default`, `app::tests::confirmed_models_are_remembered_per_server` | Searchable bounded pickers, `/model default show|set|clear [user|project]`, bare `/effort`, project/application pin precedence and per-server recent persistence are covered; no match cannot submit. The variant picker, bare `/effort` and the effort keys appear only when the current model has variants in the loaded catalog (`catalog::tests::only_a_model_with_variants_reports_variants_to_choose`, `app::tests::a_bare_effort_on_a_model_without_variants_opens_no_picker`) | Verify against a live catalog, remote target and a second process writing another scope |
| Queue, steer | `src/domain/composer.ts`, `src/ui/queued-preview.tsx` | `app/composer_workflow.rs` | Admission, queue and settlement, `QueueRequest` | `app/queue.rs`, `queues.rs`, `app/draw.rs` | `app::tests::busy_enter_queues_and_f6_steers_explicitly`, `app::tests::queue_overlay_cancels_the_exact_second_entry`, `queues::tests::a_server_and_local_entry_keep_the_same_raw_id_distinct` | Busy Enter queues once and explicit steer sends `delivery: steer` once; one projection labels both the server inbox and the Codex local queue, keeps authority-scoped identities, shows paused/unknown reasons and recalls a local entry atomically into the captured draft. The panel, preview and actions are shown only under the inbox feature or from a published durable local queue; with nothing published, `/queue` stays hidden with a one-line reason (`app::tests::queue_shown_covers_the_local_authority_branch`, `app::tests::hidden_queue_refuses_keys_steer_and_recall`, `app::tests::supported_queue_and_jobs_panels_open`, `app::tests::unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason`). Amaretto advertises the server inbox, so its queue uses that authority; the local queue is generic to harnesses without one, so a prompt sent while busy on such a harness can land there and the panel correctly appears | Verify live inbox settlement and a live Codex local queue |
| Native goal | `src/domain/native-goal.ts` | `app/command_workflow.rs` | `change_native_goal`, `NativeGoalState` | `app/operations.rs`, `goal.rs` | `app::tests::native_goal_commands_use_prepared_operations_and_never_admit_a_prompt`, `app::tests::an_unsupported_native_goal_explains_itself_and_sends_nothing` | `/goal`, `pause`, `resume`, `clear` and an objective parse to the shared native action on the captured target; a bare `/goal` only reads state; unsupported harnesses explain themselves before dispatch | Verify Codex goal readback and OpenCode plugin lifecycle live |
| Native review | `src/domain/diff.ts` review target | review workflow | `StartNativeReview`, `NativeReviewTarget` | `review.rs`, `app/operations.rs`, `app/draw.rs` | `app::tests::an_unsupported_native_review_explains_itself`, `app::tests::review_falls_back_to_an_advertised_server_command`, `review::tests::a_base_branch_needs_text_and_is_trimmed` | `/review` opens a bounded target picker (working tree, base branch or commit) only where the harness supports native review; otherwise an advertised `review` command is used or the reason is shown | Verify a real Codex review and a failed review |
| Status policy | `openStatus` | status card | `permission_policy`, `Capability` | `app/operations.rs`, `app/draw.rs` | `app::tests::a_stale_permission_policy_never_replaces_the_visible_session`, `app::tests::an_unsupported_agent_picker_explains_itself` | `/status` reads the harness's own approval/sandbox policy without changing it, shows a pending next-turn model separately, lists the location's configured MCP servers with connection state and failure text, and a stale child read cannot replace the visible session; approval and sandbox are shown exactly as reported, each half independently, with an unrecognized half shown as `unknown` (`app::draw::tests::permission_policy_is_shown_as_reported_never_guessed`) | Verify live policy values, MCP errors and unknown policies |
| Compact | `compactCommand` | `app/compaction_workflow.rs` | `prepare_compaction`, `CompactionPhase` | `app/compaction.rs` | `app::tests::compaction_acknowledgement_reports_pending_and_blocks_duplicates` | Fake request, duplicate suppression, completion event and lost acknowledgement covered. Live behavior remains unverified. | Extend refusal and route-switch coverage |
| Usage, status | `openUsage` | `app/usage_card.rs` | `client_core::usage_snapshot`, `UsageLimit` | `usage.rs`, `app/operations.rs`, `app/draw.rs`, `footer.rs` | `app::tests::usage_popup_reads_the_subscribed_detail_over_the_conversation`, `usage::tests::unknown_values_are_never_shown_as_zero`, `usage::tests::usage_windows_keep_unknown_fields_named` | Separate bounded popup reads the subscribed `SessionViewSnapshot` and the account's own usage windows; footer tokens and cost open it; missing context, cost, window length and reset are named, never zero | Verify on a live session, during disconnect and with real account windows |
| Rewind, revert | `src/domain/rewind.ts` staged rewind | `app/rewind_workflow.rs` | `rewind`, `history_revert`, `prepare_revert_*` | `rewind.rs`, `app/operations.rs` | `app::tests::local_history_plan_and_rewind_use_bounded_views_without_prompt_admission`, `rewind::tests::nothing_changes_until_the_explicit_stage_or_remove_key`, `rewind::tests::removing_turns_says_files_are_not_changed` | Fake stage/commit recorded; no prompt admitted; explicit keys only. Turn removal is labelled as history-only before confirmation and repeats that the file preview is unchanged. Staged rewind is gated on the rewind feature and turn removal on the history-revert feature alone (`app::tests::turn_removal_opens_only_under_history_revert`), so the `/rewind` picker opens on Amaretto, whose advertised rewind is the fork-checkpoint operation (`app::amaretto_defer_tests::conversation_only_rewind_stages_and_forks_on_amaretto`, `app::amaretto_defer_tests::rewind_conflict_retries_with_typed_force_on_amaretto`), while `/revert` stays hidden there; an unsupported harness keeps both hidden with a reason (`app::tests::unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason`) | Verify OpenCode staged rewind, Codex history rollback and staged-rewind clear live |
| History | Prompt history in `src/app/controller.ts` | `app/history_workflow.rs` | `history_choice`, `PromptHistory` | `history.rs`, `app/operations.rs` | `history::tests::filters_case_insensitively_and_accepts_only_a_visible_row` | Bounded picker over canonical user prompts; Enter only edits the draft | Verify storage-backed project history if exposed publicly |
| Criteria, plan | `src/domain/goal-plan.ts` | `app/plan_workflow.rs` | `goal_plan`, `GoalPlan` | `plan.rs`, `app/operations.rs` | `app::tests::criteria_and_plan_are_saved_on_this_device_only`, `plan::tests::saved_criteria_tasks_and_a_proposal_are_all_shown` | Compare-and-swap save to local storage; nothing admitted to the server | Verify adopt against a live response |
| Forms, permissions | `src/app/request-inbox-coordinator.ts` | `app/composer_workflow.rs` | `interactions`, portable actions | `question.rs`, `app.rs` | `app::tests::refusing_a_permission_targets_the_exact_request_without_a_prompt`, `app::tests::dismissing_a_form_sends_no_answer_and_keeps_the_composer`, `app::tests::two_pending_interactions_settle_out_of_order_by_session` | F4 is required to focus a request; refusal sends one exact `reject`; dismissal sends nothing; two sessions can have replies in flight and settle in either order | Verify answer submission and sensitive-field redaction live |
| Child sessions | `src/app/key-router.ts` child navigation | `app/composer_workflow.rs` | Active family and portable actions | `app.rs`, `app/operations.rs` | `app::tests::refusing_a_permission_targets_the_exact_request_without_a_prompt` (child open), `app::tests::a_cross_host_child_is_refused_rather_than_opened_on_the_wrong_host` | Same-host child navigation is covered. A cross-host child is refused without a wrong-host fallback because jobs expose a bare child ID with no owning server | Blocked by the portable contract: cross-host child identity needs a core change |
| Shell jobs | `src/domain/shell-job.ts` job controls | `app/command_workflow.rs` | Portable actions | `jobs.rs`, `app/operations.rs` | `app::tests::a_failed_shell_stop_is_reported_not_claimed_as_killed` | A stop failure reports the failure rather than claiming the shell was killed; jobs panel buffer tests pass. F12, the footer counts and their manage action appear only under the jobs feature (`footer::tests::unsupported_jobs_hide_the_counts_and_the_manage_action`) | Verify targeting and successful cancellation live |
| Diff | `src/domain/slash-command.ts` diff options | `app/command_workflow.rs` | Session change projection, `DiffReview::begin(from, to)` | `changes.rs`, `diff_view.rs` | `app::tests::diff_turn_uses_the_newest_user_message_boundary`, `changes::tests::an_unavailable_reason_is_shown_and_a_superseded_reply_is_ignored` | `/diff` reads the server newest turn; `/diff turn` starts at the newest projected user message and falls back to the newest turn with a notice when no user turn is loaded; a superseded reply cannot replace the current scope and an unavailable reason is shown verbatim | Verify a live turn boundary, a live no-turn session and a reconnect |
| Copy, export | `src/app/controller.ts` | `app/command_workflow.rs` | Portable transcript and export | `clipboard.rs`, `export.rs`, `service.rs` | `service::tests::export_preserves_source_and_an_existing_destination` | `/copy` writes the latest whole response in canonical order; `/export` asks the shared runtime for the ordered transcript, stages it and never overwrites an existing destination, reporting the message count | Verify clipboard refusal and a live export on a physical terminal |
| Drafts, mentions | `src/domain/composer.ts` | `app/composer_workflow.rs` | Draft recovery and coordinator | `draft_store.rs`, `completion.rs`, `editor.rs` | `completion::tests::a_typed_reference_offers_agents_then_server_files` | Recovery and bounded `@agent`/file mention completion pass; a reference the server cannot resolve stops the send; attachments are the adapter's server-resolved references, never local bytes; Margarita imposes no byte limit of its own, because admission is the harness prompt policy enforced in OpenClient (Amaretto reports 32 MiB and its admitted kinds, Codex reports none) | Verify delayed attempt preserves edits and a Codex skill mention |
| Transcript, search | `src/app/transcript-store.ts` | `transcript_surface.rs` | Presentation, projection, family cache | `transcript.rs`, `selection.rs`, `app/draw.rs` | `transcript::tests::a_short_final_assistant_reply_is_painted_without_a_large_delta`, `transcript::tests::prepending_older_history_keeps_the_anchored_row` | Corpus, scroll, short-final-reply and prepend-anchor tests pass; measured responsiveness is recorded in `opencode-performance.md` | Verify streaming bursts live |
| Exit, help | `src/app/key-router.ts` | `app/command_workflow.rs` | `LocalInvocation` vocabulary | `main.rs`, `app.rs`, `app/draw.rs` | `tests::the_terminal_guard_restores_the_terminal_on_drop`, `help::tests::every_local_command_appears_in_the_help_rows` | Dropping the terminal guard writes the keyboard-flags pop, mouse-capture disable and bracketed-paste disable in order and runs the ratatui restore hook (alternate screen off, raw mode off), proven with an injected writer and restore closure; help rows are generated from the command registry, so they cannot drift from completion | Verify exit and restoration on a physical terminal (the B9 matrix) |

## Local command coverage

All `LocalInvocation` variants are matched explicitly; there is no
debug-format-name fallback.

| Local invocation | Margarita behavior | Evidence |
|---|---|---|
| `Compact`, `Status`, `Usage` | Prepared compaction; session inspector; bounded usage popup | Compaction and usage tests above |
| `Rewind`, `Revert` | Bounded turn picker; staged preview/stage/commit/clear; remove-turns confirmation | `app::tests::local_history_plan_and_rewind_use_bounded_views_without_prompt_admission` |
| `Criteria`, `Plan` | Device-local compare-and-swap document; `/plan propose` sends one visible ordinary prompt | `app::tests::criteria_and_plan_are_saved_on_this_device_only` |
| `History` | Bounded filter over loaded canonical user prompts; Enter only edits the draft | `history::tests::filters_case_insensitively_and_accepts_only_a_visible_row` |
| `New`, `Sessions`, `Fork`, `Rename`, `Queue`, `Steer`, `Agent`, `Model`, `Effort`, `Transcript`, `CopyLastResponse`, `Diff`, `Export`, `Help`, `Interrupt` | Existing behavior retained | Existing suite |
| `/model default [show\|set\|clear] [user\|project]` | Frontend extension over the shared revisioned pin record; a project pin outranks an application pin, inheritance and the server default, while an explicit CLI/picker choice is never replaced | `app::tests::model_default_pins_and_clears_the_confirmed_model`, `app::tests::a_project_pin_outranks_inheritance_and_the_server_default`, `model_defaults::tests::the_default_action_and_scope_match_the_reference_grammar` |
| Bare `/effort` | Opens the existing model picker on the current model's variants; the default row clears an explicit variant | `catalog::tests::bare_effort_unfolds_the_current_model_and_keeps_its_identity`, `app::tests::a_bare_effort_opens_the_existing_picker_on_the_current_model` |
| `/diff turn` | Requests changes from the newest projected user message; with none loaded it shows the newest turn and says so | `app::tests::diff_turn_uses_the_newest_user_message_boundary` |
| `/queue` (panel and actions) | Shown only under the server inbox feature or from a published durable local queue. The local queue is generic to every harness without an inbox, so a busy prompt can land there and the panel appears; otherwise hidden with a one-line reason in help and on open | `app::tests::queue_shown_covers_the_local_authority_branch`, `app::tests::hidden_queue_refuses_keys_steer_and_recall`, `app::tests::unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason` |
| `/rewind`, `/revert` | Staged rewind gated on `Feature::Rewind` (a fork-checkpoint rewind on Amaretto); turn removal gated on the history-only operation, which Amaretto does not advertise, so `/revert` stays hidden there | `app::tests::unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason`, `app::tests::revert_requires_the_history_only_operation` |
| Jobs panel (F12, footer) | Shown only under `Feature::Jobs`; footer counts and manage action hidden with it | `footer::tests::unsupported_jobs_hide_the_counts_and_the_manage_action` |
| Bare `/effort` with no variants | No picker opens; one line says the model has no variants. Keys are marked unavailable in help | `app::tests::a_bare_effort_on_a_model_without_variants_opens_no_picker`, `catalog::tests::only_a_model_with_variants_reports_variants_to_choose` |

Recent model choices are appended to the shared per-server list whenever a
model is confirmed by a switch or a created session. Margarita does not bind a
separate "next recent model" key: its `F2` is already Sessions, and no
unconfirmed key binding was added.

Intentional deviations, because the portable contract exposes no matching
operation to Margarita:

- `/keys`, `/quit`, `/servers`, `/copy` and a `/copy` selector are not local
  commands. They are not advertised in help or completion. `/copy` and
  `/copy last` both copy the latest whole response, which is the shared
  `LocalCommand::Copy` behavior. Pairing and unpairing are startup flags
  (`--pair`, `--unpair`) because they change which saved profile is registered
  before the terminal opens; no in-session matching command was invented.
- Native goal follow-up resumption after an interrupt is left paused. The
  portable snapshot has no goal-specific read revision with which to prove a
  fresh pause, so no automatic resume is attempted.
- A side question has a typed runtime action but no shared local-command
  spelling, so Margarita does not invent a slash command for it. A prompt
  always goes through ordinary admission.
- The shared snapshot exposes a per-location MCP inventory but no comparable
  configured-skill list. `/status` shows the MCP servers and their state; skill
  entries remain visible in the transcript, and no second skill catalog was
  invented locally.
- The project and worktree context is the session's server spelling shown
  verbatim in `/status` and the session overview; no local `cwd` substitution
  is made for a remote location.

