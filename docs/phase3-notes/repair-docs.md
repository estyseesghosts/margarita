# Repair docs: Amaretto documentation and honest capability gating

Historical note, 2026-12-15 (audit2 #35): this note records the
repair as it landed. Its capability claims about Amaretto are stale:
the current backend advertises inbox, rewind and jobs. The gating it
describes was and remains capability-driven, so read the harness
names below as the shapes at repair time, not as current support.

Margarita claimed OpenCode and Codex only, in the README, in BUILD.md
and in the parity matrix, while `--harness amaretto` already attached to
a running daemon. The UI also opened panels a harness could only
refuse. Both are repaired here, with no new UI: what a harness does not
advertise is hidden, and help says why in one line.

## What Amaretto does

A saved Amaretto profile supplies a daemon socket and a working
directory. With `--harness amaretto` and no `--profile`, the one saved
Amaretto profile wins when exactly one exists; several are listed
rather than guessed between; with none saved, Margarita attaches
ephemerally to the daemon already running at its default socket
(`$XDG_RUNTIME_DIR/amaretto/amaretto-daemon.sock` when that variable is
set and is a directory, otherwise
`<state dir>/run/amaretto-daemon.sock`). When no daemon is running the
refusal names the socket it checked. Margarita never starts, stops or
configures the daemon. The ephemeral attachment saves no profile;
its server identity is deterministic per socket path, so repeat
launches reuse the same storage database instead of minting a fresh
one each time.
`--print` and `--json` stay OpenCode-only.

## What the UI now hides, and on what evidence

The queue panel, preview, footer count and steer, recall and remove
actions appear only under the server inbox feature, or from a
published durable local queue. A harness without a server inbox is
not the only shape that queues locally: the runtime queues locally
for every harness without an inbox (`queues_locally()` is exactly
`!supports(Feature::Inbox)`), so a prompt sent while busy there
can land in the durable local queue and the panel then correctly
appears for it. Until a prompt has queued that way, `/queue` refuses
in one line and nothing queue-shaped is painted.

`/rewind` is staged file rewind and needs the rewind feature.
`/revert` is history-only turn removal and needs that operation:
Codex advertises history revert, OpenCode advertises staged rewind
instead, and the existing test pins `/revert` refusing on OpenCode.
A harness advertising neither keeps both pickers hidden. The
gate therefore follows the operation each mode performs, not one
feature for both names.

The jobs panel behind F12, the footer shell and agent counts and
their manage action appear only under the jobs feature. A harness
without that feature paints none of that.

The variant picker, a bare `/effort` and the effort keys appear only
when the current model has variants in the loaded catalog. A model
without any gets one line saying so, on every harness.

`/status` shows the permission policy exactly as reported, approval
and sandbox independently; an unrecognized half reads `unknown`
instead of being filled in from the other half or a default.

Margarita attaches no local file bytes and imposes no attachment
limit of its own. Admission is the harness prompt policy enforced
inside OpenClient: Amaretto reports 32 MiB for PNG, JPEG, GIF, WebP
and PDF, Codex reports no admitted attachments. No limit is invented
in the terminal, and none is displayed there either, because the
snapshot Margarita reads carries no prompt policy to display.

## Evidence

Gate tests run against the fake OpenCode server with its capabilities
replaced by the unsupported-all shape, plus the supported shapes
beside them: `unsupported_queue_jobs_and_rewind_stay_hidden_with_a_reason`,
`supported_queue_and_jobs_panels_open`,
`a_bare_effort_on_a_model_without_variants_opens_no_picker`,
`only_a_model_with_variants_reports_variants_to_choose`,
`unsupported_jobs_hide_the_counts_and_the_manage_action`,
`permission_policy_is_shown_as_reported_never_guessed`,
`unavailable_commands_and_keys_carry_a_one_line_reason`,
`queue_shown_covers_the_local_authority_branch`,
`hidden_queue_refuses_keys_steer_and_recall`,
`cycle_effort_refuses_a_model_without_variants`,
`turn_removal_opens_only_under_history_revert` (the gate itself, both
directions: no fake Codex harness exists in this repo to drive a full
positive `/revert` through the supervisor, and Codex history rollback
was already verified live) and `help_unavailable_names_the_hidden_surface`.
Daemon discovery was already covered by the startup tests named in
the parity matrix.
