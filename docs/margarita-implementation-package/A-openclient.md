# Workstream A: add and repair OpenClient

Runs in phase 1, in parallel with workstream B. Repository:
`estyseesghosts/openclient`, starting from `b91dade`.

## Goal

Give Margarita the server-backed facts its UI needs, and fix the shared-core
defects that make it look unstable. Everything here is renderer-neutral:
OpenClient must not learn about Ratatui, colours or layout (OpenClient
`AGENTS.md`: "Keep frontend renderers outside this workspace").

## Ground rules for this workstream

- OpenClient has more than one consumer: Margarita, and `apps/cli` in this
  repository (Margarita's docs also mention the Sandcat desktop client). Any
  change to a public type in `runtime`, `projection`, `presentation` or
  `harness-api` must keep every consumer compiling. Add fields; do not rename
  or remove them in this workstream.
- New fields that a backend may not report are `Option<T>`. `None` means
  unknown. Never default an unknown number to zero (Margarita contract 4).
- Do not edit protocol fixtures or their pins to make a test pass (OpenClient
  `AGENTS.md`). If a fixture is wrong, explain the evidence in the commit.
- Run `cargo fmt`, `cargo clippy --workspace --all-targets --locked -D warnings`
  and `cargo test --workspace --locked` from the repository root.

## Task list

| ID | Task | Needed by |
| --- | --- | --- |
| A1 | Stop rejecting streamed parts with "inconsistent part kind" | B (stability), C2-07 |
| A2 | Keep benign protocol diagnostics out of `last_error` | B20 |
| A3 | Rebuild presentation rows incrementally while shells are live | B19, C2-09 |
| A4 | Publish when the current busy period started | C2-07 |
| A5 | Publish the current turn's output tokens | C2-07 |
| A6 | Give diff lines real line numbers, with provenance | C2-06 |
| A7 | Show interruption markers in Compact mode | C2-04 |
| A8 | Publish a running child session's activity facts | C3-04 |
| A9 | Release and pin the new revision in Margarita | Gate for workstream C |

Not tasks, by decision:

- **Rejecting a permission with a written reason.** `PermissionReply`
  (`crates/harness-api/src/interactions.rs:30-37`) is `Once`, `Always` or
  `Reject`, with no message. Neither backend's wire format carries one in this
  revision. Do not add a message field that nothing sends.
- **Monitors as a task type.** `JobInfo.kind`
  (`crates/harness-api/src/session_values.rs:314-315`) carries whatever the
  server reports. Do not invent a `monitor` kind.

---

## A1. Stop rejecting streamed parts with "inconsistent part kind"

**Why.** Live OpenCode 2.4.3 produced `conversation update rejected: content
ordinal 0 has an inconsistent part kind` mid-stream (Margarita
`docs/live-evidence/2026-12-04-m4-attempts.txt:14-22`, and the open P1 row in
Margarita `tests/fixtures/defects.md`). The error comes from
`crates/conversations/src/event.rs`:

- `ensure_part` (around lines 329-376) rejects when the part already stored at
  that ordinal is a different kind (`Text` vs `Reasoning`), unless it is
  `ContentPart::Unknown(None)` (line 371).
- `update_text` (lines 377-405) rejects the same mismatch (line 392).
- The tool placement path (lines 509-522) rejects a non-tool part where a tool
  arrives.

The runtime then sets `last_error` and re-fetches the history tail
(`crates/runtime/src/supervisor/events.rs:624-636`). The final text is right,
but the user sees a red error notice, and every rejection costs a history
fetch in the middle of streaming. Ordinals come straight from the server's v2
events (`crates/backend-opencode/src/conversation.rs:401-509`,
`part_target`).

**Instructions.**

1. Capture the failing sequence. Add a test-only recorder in
   `backend-opencode` that can log raw `protocol_v2::EventEnvelope` JSON for
   one session to a file when an environment variable is set (name it
   `OPENCLIENT_RECORD_EVENTS=<path>`). Default off. Never record outside an
   explicit opt-in. Run one long streaming prompt against a disposable
   OpenCode 2.4.3 (same setup as the live evidence file) and keep the file.
2. Find the exact events at the rejected ordinal. Write down, in the commit
   message, which event types arrived for ordinal 0 and in what order (for
   example `session.reasoning.started` then `session.text.started` at the same
   ordinal, or an `EntryReplaced` hydration that reorders parts while deltas
   continue).
3. Turn the capture into a deterministic test in `crates/conversations/src/tests.rs`
   or in the `backend-opencode` replay tests: feed the recorded events in
   order and assert the store's final parts and that no event returns `Err`.
   This test must fail before the fix.
4. Fix the cause in the narrowest place, according to what step 2 shows:
   - If the server legitimately reuses an ordinal for a new part after the
     previous part at that ordinal ended (it was finalized with a
     `*.ended` event), allow replacing an *ended* part of another kind, and
     record that the earlier part was superseded. Do not allow replacing a
     part that is still streaming.
   - If an authoritative message snapshot (`EntryReplaced`) reorders parts,
     the snapshot wins: replace the parts wholesale and drop pending deltas
     for ordinals the snapshot no longer has.
   - If neither explains it, stop and report the capture; do not guess.
5. Keep the reconcile fallback in `events.rs:624-636` for genuinely
   inconsistent streams. Change only what is user-facing: when the follow-up
   history tail succeeds, clear the `conversation update rejected` text from
   `last_error`, so a repaired stream does not leave an error notice behind.
   Keep the diagnostic in the session view's `history_error` until the
   reconcile finishes, as now.

**Deliverables.**

- The recorder (opt-in), the replay test, the fix and a note in OpenClient's
  changelog or docs naming the cause.
- A second test proving that a real inconsistency (a tool event at an ordinal
  that holds streaming text) still reconciles through the history tail.

**Avoid.**

- Do not "fix" it by always overwriting the stored part. That hides real
  corruption and can drop text the user already saw.
- Do not swallow the error without reconciling.
- Do not fix it in Margarita. Margarita's own docs say this needs a
  shared-core reproducer.

**Regression traps.**

- `usage_revision_tracks_reported_tokens_but_skips_text_deltas`
  (`crates/conversations/src/tests.rs:329`) relies on text deltas not
  bumping the usage revision. Keep it passing.
- `SparsePartGap` and `OrdinalTooLarge` checks (event.rs:333-350) protect
  against hostile ordinals. Do not loosen them.
- Codex uses the same store. Run the Codex replay tests
  (`crates/backend-codex/src/replay_tests.rs`).

**Verify.** The new replay test fails before and passes after. A live opt-in
run shows no `conversation update rejected` notice for a long streamed reply.

---

## A2. Keep benign protocol diagnostics out of `last_error`

**Why.** An unknown server event type sets
`last_error = "unrecognized server event"` once per epoch
(`crates/runtime/src/supervisor/events.rs:130-137`). Margarita shows every new
`last_error` as a notice, coloured red when it contains words like "error"
(Margarita `src/app.rs:933-962`, `src/app/draw.rs:999-1007`). An event this
client does not understand is not a user-facing failure; the live evidence
shows it appearing during an ordinary prompt.

**Instructions.**

1. Add a separate, bounded diagnostics list to the published server snapshot,
   for example `pub diagnostics: Vec<Diagnostic>` on the runtime snapshot
   with `Diagnostic { kind: DiagnosticKind, text: String, at_ms: i64 }`.
   Keep at most 16 entries; drop the oldest.
2. Route `ServerChange::Unknown` there instead of `last_error`. Include the
   event's `type` string in the text so it can be implemented later.
3. Leave `ServerChange::Undecodable` (lines 125-129) on `last_error`: a
   decode failure of a known event is a real problem.
4. Document the field: diagnostics are for `/status` and logs, not for
   notices.

**Deliverables.** The new field, the routing change, tests in
`crates/runtime/tests/supervisor.rs` (there is an existing assertion on the
old text at line 5123; update it to assert the diagnostic instead, and keep a
test that `Undecodable` still sets `last_error`).

**Avoid.** Do not delete the information; move it. Do not log the full event
payload (it can contain user content); log the type and size.

**Regression traps.** `apps/cli` may read `last_error`. Grep the workspace for
`last_error` and check every reader still behaves.

**Verify.** Unit test: an unknown event leaves `last_error` as `None` and
adds one diagnostic; a second unknown event in the same epoch does not add a
second entry with the same type.

---

## A3. Rebuild presentation rows incrementally while shells are live

**Why.** `TranscriptState::apply`
(`crates/presentation/src/transcript.rs:548-640`) takes the incremental path
only when `shell_outputs.is_empty() && !self.shells_cached` (lines 573-577).
Once any shell output exists in the session, every update rebuilds every row
with `build_rows` (line ~628). Shells are exactly when updates arrive fastest,
so long sessions with shells get slower with every update. Margarita then
does its own per-update work on top (see B19).

**Instructions.**

1. Keep a per-shell signature of what each shell row last rendered: the
   `ShellOutputView` fields `shell_id`, `cursor`, `size` and `truncated`
   (`crates/runtime/src/snapshot.rs:556-569`).
2. In `apply`, compute the incremental cut as today (`incremental_cut`,
   line 679) even when shell outputs exist.
3. After the cut, find the earliest presentation row of kind
   `PresentationKind::Shell` whose shell signature changed. Move the cut row
   back to that row if it is earlier than the item cut. Rebuild from there
   with `build_rows_from`.
4. If no shell changed and no item changed, return `ListPlan::None` without
   rebuilding.
5. Keep the `auto_expanded` bookkeeping exactly as the existing incremental
   branch does (lines 593-612).

**Deliverables.** The change and these tests in the presentation crate:

- A session with 500 items and one live shell at the end: a shell output
  update rebuilds only the last row (`last_rebuilt_rows == 1`).
- A shell in the middle of history whose output changes: rows from that shell
  onward are rebuilt; rows before it are untouched (compare `Arc` pointers or
  `content_rev`).
- Switching `detailed` still forces a full rebuild.

**Avoid.** Do not compare shell tails by string equality on every update; the
cursor and size already change when output does. Do not cache anything that
depends on terminal width here; width belongs to the renderer.

**Regression traps.** The reconciliation plan (`reconciliation_from`) must
still report correct inserts and updates. Margarita's
`transcript::tests::prepending_older_history_keeps_the_anchored_row` and
`transient_snapshot_keeps_the_reading_position` depend on stable row ids.

**Verify.** New tests pass. Add a benchmark (ignored test) that applies 200
shell output updates to a 2,000-item session and prints the time, and record
before and after numbers in the commit message.

---

## A4. Publish when the current busy period started

**Why.** The server reports when execution last began
(`busy_ms` on `harness_api::SessionInfo`, `crates/harness-api/src/backend.rs:200`),
and the runtime uses it to decide activity
(`crates/runtime/src/supervisor/sessions.rs:29-34`), but `SessionSummary`
(`crates/runtime/src/snapshot.rs:211-256`) exposes only `idle_ms`. Margarita
therefore times a turn from its own local `Instant`
(`activity_started`, Margarita `src/app.rs:804-819`), which resets when you
switch sessions or reconnect, and is wrong after a restart.

**Instructions.**

1. Add `pub busy_ms: Option<f64>` to `SessionSummary` with the doc comment
   "When the server reports the current execution began, in milliseconds
   since the epoch; `None` when not reported."
2. Fill it in `summary_from_info` (sessions.rs) from `session.busy_ms`, and
   wherever events update activity.
3. Also publish the server clock offset you already track
   (`self.connection.server_now_ms`, events.rs:120-123) as
   `server_now_ms: i64` on the server snapshot, so a frontend can compute
   elapsed time without trusting the local clock blindly.

**Deliverables.** Fields, filling code, tests that a busy event sets
`busy_ms` and an idle event leaves the last value in place.

**Avoid.** Do not compute an elapsed duration in OpenClient; publish the
instant. Do not set `busy_ms` from local time when the server sent none.

**Regression traps.** `SessionSummary` is constructed in tests across the
workspace and in Margarita's tests (`src/requests.rs:461`). Adding a field
breaks struct-literal construction. Provide a `Default`-style test helper or
update the literals in the same commit, and note in the A9 pin bump that
Margarita's test helpers need the new field.

**Verify.** Runtime test with the fake server: start a prompt, read the
snapshot, `busy_ms` is `Some` and not later than `server_now_ms`.

---

## A5. Publish the current turn's output tokens

**Why.** Margarita's throbber shows elapsed time only, because "The runtime
snapshot has lifetime totals, not per-turn output usage" (Margarita
`src/app/draw.rs:932-934`, which always passes `output_tokens: None`). The
data exists: each assistant entry carries `usage: Option<Usage>`
(`crates/harness-api/src/conversation.rs:246` and `:257`), and
`projection::usage::message_usage` (`crates/projection/src/usage.rs`, from
around line 138) already walks the messages to build
`ActiveConversation.usage` (`crates/runtime/src/snapshot.rs:450`).

**Instructions.**

1. Add to `projection::usage::MessageUsage` a field
   `pub current_turn: Option<TurnUsage>` with
   `pub struct TurnUsage { pub output_tokens: f64, pub reasoning_tokens: f64, pub steps: u64 }`.
2. In `message_usage`, find the newest user entry. Sum `output` and
   `reasoning` from every assistant entry after it whose `usage` is `Some`.
   If none of them has usage yet, leave `current_turn` as `None` (not zero).
3. Recompute only when `usage_revision` changes (the conversations store
   already tracks it, `crates/conversations/src/store.rs:83-84`), so text
   deltas do not cost a walk.

**Deliverables.** The type, the computation, and tests: a turn with two
assistant steps reporting 120 and 80 output tokens gives 200; a turn with no
reported usage gives `None`; a new user message resets to `None`.

**Avoid.** Do not estimate tokens from text length. Margarita's spec mentions
a character-divided-by-four estimate in the reference; Margarita's contract 4
forbids that. Server-reported or nothing.

**Regression traps.** `MessageUsage` is behind an `Arc` and compared for
change detection; make sure the new field participates in equality so a
usage-only update republishes.

**Verify.** Unit tests above, plus one runtime test with the fake server that
emits usage on a step and asserts `active.usage.current_turn`.

---

## A6. Give diff lines real line numbers, with provenance

**Why.** `DiffLine` is `{ kind, text }` only
(`crates/projection/src/tools.rs:46-51`). Margarita cannot draw a line-number
gutter, and its own progress record says "No line numbers are invented
because `DiffLine` carries none". The reference draws a gutter of
`digits + 3` cells (number, two spaces, marker). Real numbers are only known
when the patch came from the server: `edit_diff`
(`tools.rs:467-503`) prefers `metadata.diff`/`patch`/`patchText`, but falls back
to `unified()` (lines 505-528), which synthesizes `@@ -1,n +1,m @@` from
`oldString`/`newString` and so does not know where in the file the edit is.

**Instructions.**

1. Extend `DiffLine` with `pub old_line: Option<u32>` and
   `pub new_line: Option<u32>`.
2. Extend `DiffPreview` with `pub numbered: bool`: `true` only when the patch
   came from server metadata or `patchText` (the first two sources in
   `edit_diff`), `false` for the `unified()` fallbacks.
3. In `parse_patch` (lines 539-575), when `numbered` is true, parse each
   `@@ -a,b +c,d @@` header and number lines from it: context lines advance
   both counters, `-` lines advance old only, `+` lines advance new only.
   Header lines get `None` for both.
4. When `numbered` is false, leave every number `None`.

**Deliverables.** Fields, parsing, tests with: a two-hunk server patch
(numbers restart at each hunk header), a malformed header (numbers stay
`None` for that hunk, no panic), and a synthesized `oldString/newString` diff
(`numbered == false`, all numbers `None`).

**Avoid.** Do not number synthesized diffs starting at 1. That is exactly the
invented figure Margarita's contract forbids.

**Regression traps.** `DIFF_LINES` bounding and the `hidden` count
(lines 556-566) must stay identical; Margarita's `large-diff` corpus case
(`tests/fixtures/defects.md`) depends on them.

**Verify.** Unit tests above; Margarita's corpus tests still pass after the
pin bump (A9).

---

## A7. Show interruption markers in Compact mode

**Why.** `build_rows_from` emits rows for `ItemKind::Marker` only when
`detailed` (`crates/presentation/src/transcript.rs:1017-1022`, the
`Reasoning | System | Skill | Marker` arm). An interrupted turn therefore
shows nothing in Compact mode. This is the open P2 row `interrupted-work` in
Margarita's `tests/fixtures/defects.md`.

**Instructions.**

1. Split the arm. Keep `Reasoning`, `System` and `Skill` Detailed-only.
2. For `Marker`, push a content row in both modes when the marker is an
   interruption or a cancellation. Check how markers are created in
   `crates/projection/src/projector.rs` to find the field that distinguishes
   an interruption marker; if there is none, add one
   (`pub marker: Option<MarkerKind>` on `TranscriptItem`) and set it where the
   interruption is projected.
3. Other marker kinds stay Detailed-only.

**Deliverables.** The change and a presentation test: a conversation with an
interrupted turn yields the marker row in Compact and in Detailed.

**Avoid.** Do not show every marker in Compact; that reintroduces the noise
the split exists to hide.

**Regression traps.** Margarita's corpus case `interrupted-work` has a
"deliberately empty" Compact expectation (`tests/fixtures/defects.md`). After
the pin bump, workstream C (C2-04) updates that expectation. Note this in the
A9 hand-off.

**Verify.** Presentation test; Sandcat/`apps/cli` consumers still build.

---

## A8. Publish a running child session's activity facts

**Why.** The reference lists running subagents below the prompt with their
current activity, elapsed time and token count. Margarita can already find a
child's `SessionSummary` (it has `tokens`, and after A4 `busy_ms`) by the job's
`child_session_id` (`JobInfo`, `crates/harness-api/src/session_values.rs:311-328`).
What it cannot get without opening the child is "what is the child doing
right now": the newest running tool's label.

**Instructions.**

1. Add to the runtime a bounded, opt-in watch on child sessions:
   `ServerHandle::watch_children(parent: SessionKey, enabled: bool)`.
   While enabled, the supervisor keeps a lightweight subscription to each
   child session of `parent` that has a running job, at most 8 children.
2. For each watched child, publish
   `ChildActivity { session: SessionKey, label: Option<String>, category: Option<ToolCategory>, tool_calls: u64 }`
   in a new snapshot map `child_activity`. `label` is the label of the newest
   `ToolChild` with `ItemStatus::Running` in the child's projection (the same
   rule Margarita uses for its own session in `running_activity`,
   Margarita `src/app/draw.rs:1029-1051`). `tool_calls` is
   `MessageUsage.activity.tool_calls` for the child.
3. Unsubscribe when the job ends, when `enabled` turns false, or when the
   parent changes.

**Deliverables.** The API, the map, the bounding, and runtime tests with the
fake server: a parent with two running child jobs publishes two entries;
finishing one removes it; disabling removes both.

**Avoid.** Do not load full child histories. Only the newest page is needed.
Do not keep watching finished children.

**Regression traps.** Subscriptions count against the same connection as the
foreground session. Make sure opening a child as the active session
(Margarita `open_child`, `src/app.rs:1894`) reuses the existing subscription
rather than creating a second one.

**Verify.** Runtime tests above; a soak test (ignored) that starts and ends
50 child jobs and checks the subscription count returns to zero.

---

## A9. Release and pin the new revision in Margarita

**Why.** Workstream C reads the fields A4-A8 add. Margarita pins OpenClient
by `rev` in fourteen places in `Cargo.toml` (ten dependencies, four
dev-dependencies).

**Instructions.**

1. When A1-A8 are merged, tag the OpenClient revision.
2. In Margarita, update every `rev = "b91dade..."` in `Cargo.toml`
   (dependencies and dev-dependencies) to the new revision in one commit. Run
   `cargo update -p client-core` etc. only as needed to refresh `Cargo.lock`.
3. Fix struct literals the new fields break (A4's `SessionSummary`, A6's
   `DiffLine`) in Margarita tests, using `..Default::default()` where the
   type allows it.
4. Run Margarita's full verification set on Linux and Windows.

**Deliverables.** One Margarita commit "build: pin OpenClient <rev>", green on
both platforms, with a list in the commit message of the new fields now
available and which C tasks use them.

**Avoid.** Do not pin a branch name. Do not mix the pin bump with feature
work.

**Regression traps.** `tests/dependency_boundary.rs` in Margarita checks the
dependency set. If A added a dependency to a crate Margarita pulls in, that
test tells you; resolve it in OpenClient, not by editing the boundary test.

**Verify.** Full suite green; `cargo tree -d` shows no duplicate OpenClient
crates.
