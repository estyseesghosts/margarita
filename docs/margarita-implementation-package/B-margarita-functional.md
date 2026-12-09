# Workstream B: fix Margarita's functional deficiencies

Runs in phase 1, in parallel with workstream A. Repository:
`estyseesghosts/margarita`, starting from `80b019c`, still pinned to OpenClient
`b91dade`.

## Goal

Make Margarita steady to type in, steady to look at, and impossible to crash
or close by accident, on Windows and Linux. This workstream changes behaviour,
not looks. Where a task touches painting, it keeps today's colours and
glyphs; workstream C restyles later.

## Ground rules for this workstream

- Do not restyle. No new colours, glyphs or wording beyond what each task
  specifies. Use the constants already in `src/theme.rs`.
- Every task keeps the event loop rule that B1, B4 and B6 establish: **the
  event loop never awaits disk or network work inline.** Spawn it on the
  `effects` `JoinSet` (`src/app.rs:456`) and handle the result in
  `App::complete` (`src/app/operations.rs:2273`). The existing
  `Completion::MentionFiles` flow (`src/app.rs:1170-1213`) is the model to
  copy.
- Some tasks are best done in order. B4 must land before B16 (B16 aborts
  tasks and relies on B4 ignoring cancellations). B1 must land before B2 and
  B11 (both create many edits).

## Task list

| ID | Task |
| --- | --- |
| B0 | Linux verification baseline and an honest key-latency benchmark |
| B1 | Save drafts in the background, debounced |
| B2 | Collapse very large pastes into a reference |
| B3 | Do not redraw on mouse motion |
| B4 | Survive a failed background operation, and keep an error log |
| B5 | Report a stopped client service instead of exiting silently |
| B6 | Open sessions without blocking the event loop |
| B7 | Use the item index in `row_style` |
| B8 | Make copy work on Linux |
| B9 | Make Shift+Enter add a newline on Linux, with fallbacks |
| B10 | Move the caret between lines before walking history |
| B11 | Add readline editing keys to the composer |
| B12 | Stop Space from being swallowed |
| B13 | Double Esc clears the draft |
| B14 | Add Linux-safe alternatives for function-key actions |
| B15 | Answer permissions with the replies the request accepts |
| B16 | Fix @ mention acceptance, lookup and errors |
| B17 | Generate the help list from the command registry |
| B18 | Stop the transcript from jumping |
| B19 | Stop re-parsing a whole streaming message on every update |
| B20 | Keep benign diagnostics out of red notices |

---

## B0. Linux verification baseline and an honest key-latency benchmark

**Why.** Margarita's docs waive Linux entirely
(`docs/opencode-verification.md`, README "Known gaps"). The suite does pass on
Linux (the audit ran 193 unit, 4 corpus, 2 dependency-boundary and 3 print
tests green). The published key-latency figures (300-500 ns,
`docs/opencode-performance.md`) come from
`measure_long_session_draw_latency`, which builds `App::new(None, None)`
(`src/app.rs:3834`): with `storage = None` it never runs the draft write that
every real keystroke runs (`src/app.rs:1483-1520`). With storage the audit
measured 318 µs p50, 686 µs p95, 1.14 ms max on an SSD.

**Instructions.**

1. Add a second ignored test next to `measure_long_session_draw_latency`,
   named `measure_key_latency_with_storage`. Copy the first test, but build
   the app with `App::new(None, Some(service.storage()))`, open the session
   with `app.open(...)`, and time single `KeyCode::Char('a')` presses
   (not insert-plus-backspace pairs). Print p50, p95 and max.
2. Run both tests in release mode on Linux and on Windows and add a new dated
   section to `docs/opencode-performance.md` with both numbers. State
   plainly that the earlier figures excluded storage.
3. Remove the Linux waiver lines from `docs/opencode-verification.md` and
   README "Known gaps", replacing them with the date and toolchain of the
   Linux run. Keep the physical-terminal waiver until B9 is verified by hand.
4. If the owner wants CI, add a GitHub Actions workflow that runs the three
   verification commands on `ubuntu-latest` and `windows-latest` with the
   pinned toolchain. Ask first; do not add CI unasked.

**Deliverables.** The new benchmark, updated performance and verification
docs, and (only if approved) the CI workflow.

**Avoid.** Do not delete the old benchmark or its history; they are evidence.
Do not lower `rust-version` to make an older toolchain work.

**Regression traps.** None in code. Make sure the new test is `#[ignore]` so
`cargo test` stays fast.

**Verify.** Both benchmarks print figures; B1 must later bring the storage
figure down to within 2x of the no-storage figure.

---

## B1. Save drafts in the background, debounced

**Why.** Every edit awaits a durable database commit before the next frame.
`edit_session` (`src/app.rs:1483-1520`) calls `storage.write_draft(...).await`
or `remove_draft(...).await`, and OpenClient documents `write_draft` as
"Writes a draft and waits for its commit". `history()` does the same
(`src/app.rs:1866-1878`). The cost grows with draft size because
`draft_store::draft_record(&text, ...)` re-serialises the whole draft
(`src/app.rs:1505`, `:1872`).

**Instructions.**

1. Add to `App` (`src/app.rs:312-425`):

   ```rust
   /// Drafts edited since their last save, and when each save is due.
   draft_saves: BTreeMap<SessionKey, Instant>,
   ```

   Initialise it empty in `App::new`.
2. Add a constant next to the others at `src/app.rs:572-581`:

   ```rust
   /// How long typing must pause before the draft is written to disk.
   const DRAFT_SAVE_DELAY: Duration = Duration::from_millis(300);
   ```

3. Change `edit_session` so that it no longer awaits storage. Keep every
   in-memory step exactly as it is: the `edit(...)` call, `draft.history =
   None`, the `revision` increment and `drafts_mut().edited(session)`. Do not
   call `storage.next_draft_revision()` here any more. Instead insert
   `draft_saves.insert(session.clone(), Instant::now() + DRAFT_SAVE_DELAY)`.
   The function no longer needs to be `async`; make it a plain `fn` and update
   its callers (`edit`, `src/app.rs:1474`).
4. Do the same in `history()` (`src/app.rs:1829-1878`): set the text, bump
   `revision`, schedule the save. Remove its inline `write_draft`.
5. Add `fn flush_due_drafts(&mut self, effects: &mut JoinSet<Completion>, all: bool)`.
   For each entry whose due time has passed (or every entry when `all` is
   true): remove it from `draft_saves`; read the draft's current text; take a
   fresh `storage.next_draft_revision()` **at this moment**, store it in
   `draft.storage_revision`; then spawn:

   ```rust
   effects.spawn(async move {
       let result = if text.is_empty() {
           storage.remove_draft(server, scope, revision).await.map(|_| ())
       } else {
           storage.write_draft(server, scope, record).await.map(|_| ())
       };
       Completion::DraftSaved { session, result: result.map_err(|error| error.to_string()) }
   });
   ```

6. Add `Completion::DraftSaved { session: SessionKey, result: Result<(), String> }`
   to the enum (`src/app.rs:113-200`). In `App::complete`, on `Err(error)` set
   `self.notice = format!("Draft could not be saved · {error}")` (the same
   text as today). On `Ok` do nothing.
7. Call `flush_due_drafts(&mut effects, false)` at the top of each loop
   iteration in `run` (`src/app.rs:480`), before `draw`.
8. Make the loop wake for the next due save: extend `next_wakeup`
   (`src/app.rs:979-984`) to also consider the earliest `draft_saves` value.
9. Flush everything (`all = true`) at these points:
   - just before `dispatch_prompt` records the submission
     (`src/app/operations.rs:577`);
   - at the start of `open` (`src/app.rs:1327`), for the session being left;
   - after the loop ends in `run` (`src/app.rs:564`), and **await** those
     effects before `effects.abort_all()`, with a 2 s total timeout, so a
     quick exit does not lose the last keystrokes.

**Deliverables.** The change, plus these tests in `src/app.rs` tests:

- `typing_does_not_wait_for_storage`: with storage enabled, 50 key presses
  complete without any storage write having been awaited (assert
  `draft_saves` holds one entry and the stored draft is still empty), and
  after advancing past the delay and running the loop's flush, the stored
  draft equals the typed text.
- `a_submit_is_never_resurrected_by_a_late_draft_save`: type, schedule a
  save, submit, then let the stale save run; reading the stored draft gives
  nothing. This is the storage revision rule: a save's revision is taken
  when it is flushed, and `submit_draft` takes a newer one.
- `exit_flushes_pending_drafts`.

**Avoid.**

- Do not take the storage revision at edit time and write later. The revision
  must be taken at flush time, or a late write can beat a newer one.
- Do not spawn one task per keystroke. One pending save per session.
- Do not touch `submit_draft` (`src/app/operations.rs:585-587`). It is
  awaited on purpose: the prompt must be recoverable before it is sent. Once
  per submit is fine.

**Regression traps.**

- Draft recovery (`open`, `src/app.rs:1355-1450`) compares the stored draft
  to the editor. A pending, unflushed save means storage lags the editor by up
  to 300 ms. Test that switching away and back within 300 ms keeps the text
  (step 9 flushes on `open`).
- `ctrl_c` clears the draft through `edit` (`src/app.rs:881-888`); the clear
  must also be saved (an empty text removes the stored draft).
- `ComposerCapture` generations (`src/app.rs:1359-1368`) must not change
  meaning: `drafts_mut().edited(session)` is still called per edit.

**Verify.** New tests; re-run B0's storage benchmark: p95 within 2x of the
no-storage figure.

---

## B2. Collapse very large pastes into a reference

**Why.** `paste` (`src/app.rs:1097-1121`) inserts the whole pasted text into
the composer. The composer re-wraps the full text every frame
(`composer_lines`, `src/app/draw.rs:1178-1213`), and every later edit
re-serialises it to disk. A multi-megabyte paste makes every keystroke and
frame proportional to its size. The reference collapses pastes over 10,000
characters into a placeholder (spec 02 §9.1).

**Instructions.**

1. Add to `Draft` (`src/app.rs:225-233`):

   ```rust
   /// Large pasted texts shown in the composer as a placeholder.
   pastes: BTreeMap<u32, String>,
   next_paste: u32,
   ```

2. Add a constant `const PASTE_COLLAPSE_CHARS: usize = 10_000;`.
3. In `paste`, for `Route::Conversation` only: if the cleaned text has more
   than `PASTE_COLLAPSE_CHARS` characters (count `chars()`, not bytes),
   store it in `draft.pastes` under `next_paste`, increment `next_paste`, and
   insert the placeholder text instead:

   ```text
   [Pasted text #3 · 48,213 chars]
   ```

   Format the count with thousands separators. Smaller pastes insert as
   today.
4. Write `fn expand_pastes(text: &str, pastes: &BTreeMap<u32, String>) -> String`
   that replaces each exact placeholder with its stored text. A placeholder
   whose number is not in the map stays as typed.
5. Call `expand_pastes` in `submit_with_intent`
   (`src/app/operations.rs:83-...`) on `input` before anything else reads it,
   so local commands, goal parsing, classification and `dispatch_prompt` all
   see the full text.
6. Draft persistence (B1) writes the **expanded** text, so a restart never
   loses the paste. When a draft is restored (`load_recovered`,
   `src/app.rs:1456`) and its text is longer than `PASTE_COLLAPSE_CHARS`,
   collapse it back into a single placeholder.
7. Clear `pastes` and reset `next_paste` to 1 when the draft becomes empty.

**Deliverables.** The change; tests: a 50,000-character paste shows the
placeholder and submits the full text; a placeholder typed by hand with an
unknown number is sent literally; the stored draft holds the full text.

**Avoid.**

- Do not truncate the text that is sent. The user pasted it; it must reach the
  server whole.
- Do not collapse pastes in Search, Export, Catalog, History or Question
  routes; they have their own size limits.

**Regression traps.** `@` mention parsing (`client_core::file_reference::active_mention`)
runs on the composer text; make sure the placeholder contains no `@` or `/`
at its start. History recall stores user messages from the transcript, which
are the full text; recalling one over the limit should also collapse it
(reuse step 6).

**Verify.** Tests above; type 100 characters after a 1 MB paste and confirm
with the B0 benchmark approach that key latency does not grow with paste
size.

---

## B3. Do not redraw on mouse motion

**Why.** `EnableMouseCapture` (`src/main.rs:336`) turns on any-motion
tracking (crossterm writes `?1003h`). Every pointer movement arrives as
`Event::Mouse` with `MouseEventKind::Moved`; the loop handles it
(`src/app.rs:522-524`) and then draws a full frame and clones the whole
buffer (`src/app.rs:501`, `:619`). Moving the pointer across the window burns
CPU and competes with streaming redraws.

**Instructions.**

1. Add `let mut needs_draw = true;` before the loop in `run`. Replace the
   unconditional `draw(terminal, &mut app)?;` at line 501 with
   `if std::mem::take(&mut needs_draw) { draw(terminal, &mut app)?; }`.
2. Set `needs_draw = true` in every `select!` arm, except:
   - `Event::Mouse` whose kind is `MouseEventKind::Moved`: do nothing, do
     not call `app.mouse`.
   - `Event::Key` with `KeyEventKind::Release` (already ignored): no draw.
   - `Event::FocusGained`/`FocusLost`/unknown: no draw.
3. `Event::Resize` must set `needs_draw = true` (it falls into `_` today).
   Match it explicitly.
4. The timer arm (`live_redraw`) sets `needs_draw = true`.

**Deliverables.** The change; a unit test that feeds a `Moved` event through a
small extracted helper (`fn event_needs_draw(event: &Event) -> bool`) and
asserts `false`, and `true` for a left-button `Down`, a `Drag`, a wheel and
a `Resize`.

**Avoid.** Do not switch the mouse mode with raw escape sequences. On Windows
crossterm enables mouse input through the console API, not through escape
sequences, so a custom sequence would break Windows.

**Regression traps.** Drag selection (`src/app.rs:1003-1010`) must still
repaint while dragging: `Drag` events need a draw. Wheel scrolling must still
repaint.

**Verify.** Unit test above. By hand on Linux: `top` shows Margarita near idle
while you move the pointer over it.

---

## B4. Survive a failed background operation, and keep an error log

**Why.** If any spawned operation panics, `effects.join_next()` returns a
`JoinError` and `run` returns `Err("Margarita operation task failed")`
(`src/app.rs:555-559`), closing the whole UI. The live evidence also records
an unexplained close ("The TUI closed before the second scripted key",
`docs/live-evidence/2026-12-04-m4-attempts.txt:24-27`), and there is no log to
explain it.

**Instructions.**

1. Add a module `src/log.rs` with
   `pub fn append(line: &str)` that appends a timestamped line to
   `<state dir>/margarita.log`. Reuse `state_directory()`
   (`src/main.rs`, the function after `endpoint_id`); move it to a shared
   place if needed. Cap the file at 1 MB: when larger, rename it to
   `margarita.log.1` (overwrite) and start again. Ignore every I/O error
   inside `append`; logging must never fail the app.
2. Install a panic hook in `run_terminal` (`src/main.rs:327`), after
   `ratatui::try_init`, that logs the panic message and location and then
   calls the previous hook (`std::panic::take_hook` first, then
   `set_hook` with a closure that calls the old one). The old hook is
   ratatui's terminal-restore hook; it must still run.
3. In `run`, replace the `Err(error) => return Err(...)` arm with:

   ```rust
   Err(error) if error.is_cancelled() => {}
   Err(error) => {
       crate::log::append(&format!("operation task failed: {error}"));
       app.notice = "An operation failed unexpectedly · details in margarita.log".to_owned();
   }
   ```

4. Log, at the same place, the reason the loop ends: user exit, input stream
   ended, update stream closed (see B5), or an error.
5. Never log prompt text, draft text, file contents, credentials or tokens.
   Log operation kinds, session ids and error messages only.

**Deliverables.** `src/log.rs`, the hook, the arm change, a test that a
panicking spawned task leaves `run`-equivalent handling with a notice set
(extract the match into `fn task_failed(&mut self, error: JoinError)` so it
is unit-testable), and a note in `BUILD.md` saying where the log is.

**Avoid.** Do not `catch_unwind` around rendering. A panic in drawing is a bug
to fix, not to hide.

**Regression traps.** The panic hook must still restore the terminal (raw
mode off, alternate screen left). Test by hand: add a temporary
`panic!()` behind an env var, run, and confirm the shell is usable after.
Remove the temporary code.

**Verify.** Unit test; manual panic check on Linux and Windows.

---

## B5. Report a stopped client service instead of exiting silently

**Why.** When the service's update channel closes, the loop `break`s and
`run` returns `Ok(())` (`src/app.rs:529-553`, both `Closed` arms). The
terminal simply disappears, as if the user had quit.

**Instructions.**

1. In both `Closed` arms, log (B4) and return
   `Err(anyhow::anyhow!("the client service stopped unexpectedly"))` instead
   of `break`.
2. `main` already prints errors after the terminal is restored; confirm the
   message reaches stderr after `TerminalGuard` drops (`src/main.rs:330-349`).
3. Leave `events.next()` returning `None` (stdin closed) as a normal exit.

**Deliverables.** The change and a test with the fake server: shut the
service down while the app runs and assert `run` returns the error.

**Avoid.** Do not try to restart the service from the UI; that is the
runtime's job.

**Regression traps.** The normal shutdown path (`service.shutdown()` in
`main`) happens after `run` returns, so it does not trip this.

**Verify.** Test above.

---

## B6. Open sessions without blocking the event loop

**Why.** `open` (`src/app.rs:1327-1452`) awaits `service.select_session`,
`handle.subscribe_session(...)` and two storage reads inline. `refresh` can
call it (`src/app.rs:844`), and so can `open_child` and `return_to_parent`
(`src/app.rs:1894-1931`). Input and drawing stop until they finish; on a slow
remote link that is a visible freeze.

**Instructions.**

1. Split `open` into two parts.
   - `fn begin_open(&mut self, service, effects, session) -> Result<()>`:
     everything that is local and synchronous: the `activity_started` reset,
     inserting the `Draft`, `close_changes`, setting `self.session`,
     `self.route = Route::Conversation`, `transcript.reset()`, `project()`,
     clearing `notice`. Keep `service.select_session(&session).await` here:
     it only sends to a local mailbox. Then capture the `ComposerCapture`
     exactly as lines 1359-1368 do and spawn one effect that does the
     subscription and the two storage reads.
   - `Completion::Opened { session, detail, stored, captured, awaiting }`
     handled in `complete`: if `self.session != Some(session)` (the user has
     moved on), drop it. Otherwise set `self.detail` and run the existing
     recovery decision (lines 1389-1450) with `now` computed at completion
     time. The recovery code was already written to compare a capture with a
     later state; keep it unchanged.
2. Show `Opening session…` in the notice row while the effect runs, using the
   same mechanism as `creating` (`has_notice`, `src/app/draw.rs:897-899`).
3. Update `open_child` and `return_to_parent` to use `begin_open`. They
   currently restore the previous transcript when `open` fails; keep that
   behaviour for a synchronous failure from `begin_open`, and on an error in
   the completion, show the error and stay in the new session.
4. Keep the existing `open` as a thin `async` wrapper for tests that need to
   wait (it can call `begin_open` and then drive the effect to completion),
   so the dozens of existing tests keep working.

**Deliverables.** The split; tests: a slow fake storage read does not block a
key press; opening A then B quickly ignores A's late completion; draft
recovery tests still pass.

**Avoid.** Do not change the recovery rules. Do not drop `select_session`'s
error: if the session is not in the snapshot, `begin_open` still returns the
error synchronously.

**Regression traps.** `restoring_parent` handling in `project`
(`src/app.rs:1309-1319`) assumes the parent's transcript is restored when the
active conversation switches. Keep `return_to_parent`'s ordering: set
`restoring_parent` before the snapshot arrives.

**Verify.** All `app::tests` pass, including
`a_fork_completion_does_not_open_over_a_newer_navigation` and the two
interaction tests that open children.

---

## B7. Use the item index in `row_style`

**Why.** `row_style` reverse-scans every loaded item for each painted line
(`src/transcript.rs:1167-1181`:
`self.items.iter().rev().find(|item| &item.id == id)`). The identity index
`source_index` was built to remove exactly this scan (comment at
`src/transcript.rs:129-133`, and Task 21 in `docs/ui-migration-progress.md`),
but this one call was missed. The cost grows as older history is loaded.

**Instructions.** Replace the scan with `self.source_item(row)`. Keep the rest
of the function as is.

**Deliverables.** The one-line change and a test: build a `TranscriptView`
with 5,000 items, call `row_style` for the last row, and assert it returns the
user style for a user row (correctness); add an ignored benchmark that paints
a 120x36 frame with 5,000 loaded items and prints the time.

**Avoid.** Nothing else in this function should change in this task.

**Regression traps.** `source_index` is rebuilt per snapshot (`reindex`,
`src/transcript.rs:1156-1161`). Confirm it is populated before the first
paint after `apply`.

**Verify.** Test and benchmark.

---

## B8. Make copy work on Linux

**Why.** `clipboard::copy` (`src/clipboard.rs:36-52`) creates an
`arboard::Clipboard`, sets the text and drops it immediately. arboard's own
docs say that on Linux (X11 and Wayland) the content is hosted by the process
and "may become unavailable to other apps" when the last `Clipboard` is
dropped. Margarita then reports "copied … to the clipboard." and never tries
the OSC 52 fallback. arboard is also built with `default-features = false`
(`Cargo.toml`), which leaves out native Wayland support.

**Instructions.**

1. Keep one `arboard::Clipboard` alive for the program's lifetime. Store it in
   a `std::sync::OnceLock<std::sync::Mutex<Option<arboard::Clipboard>>>`
   inside `clipboard.rs`, created on first use. If creation fails, remember
   the failure and use OSC 52.
2. On Linux, if neither `DISPLAY` nor `WAYLAND_DISPLAY` is set (an SSH
   session), skip arboard and use OSC 52 directly.
3. Enable arboard's `wayland-data-control` feature in `Cargo.toml`. This adds
   dependencies: run `tests/dependency_boundary.rs` and, if it fails, ask the
   owner before changing the boundary list.
4. Inside tmux (`TMUX` set), wrap the OSC 52 sequence in tmux's passthrough
   (`\x1bPtmux;\x1b<sequence with ESC doubled>\x1b\\`).
5. Keep the `CopyOutcome` notices as they are.

**Deliverables.** The change; unit tests for the tmux wrapping and the
SSH-session decision (factor the decision into a pure function of the
environment).

**Avoid.** Do not use `SetExtLinux::wait()`: it blocks until another program
takes the clipboard, which would freeze the UI.

**Regression traps.** Windows behaviour must not change: arboard on Windows
opens the clipboard per operation; a long-lived instance is fine there, but
test copy and right-click paste on Windows.

**Verify.** By hand on X11 and Wayland: select text, release, paste into
another app. Over SSH: copy reaches the local terminal's clipboard via OSC 52
where the terminal allows it.

---

## B9. Make Shift+Enter add a newline on Linux, with fallbacks

**Why.** The newline binding is `KeyCode::Enter` with `SHIFT`
(`src/app/input.rs:223-225`). Windows reports the modifier through the
console API, which is why this works there. Most Linux terminals send the
same byte for Enter and Shift+Enter unless the kitty keyboard protocol is
enabled, and Margarita never enables it (there is no
`PushKeyboardEnhancementFlags` anywhere in `src/`). On Linux, Shift+Enter
sends the prompt.

**Instructions.**

1. In `run_terminal` (`src/main.rs:327`), after enabling paste and mouse:

   ```rust
   let enhanced = matches!(crossterm::terminal::supports_keyboard_enhancement(), Ok(true));
   if enhanced {
       crossterm::execute!(
           io::stdout(),
           crossterm::event::PushKeyboardEnhancementFlags(
               crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
           )
       )?;
   }
   ```

   Pass `enhanced` into `TerminalGuard` and, in its `Drop`, execute
   `PopKeyboardEnhancementFlags` before disabling the mouse. Do the same in
   the B4 panic hook path (the guard's `Drop` runs during unwinding).
2. Add two fallbacks that work everywhere:
   - **Ctrl+J** inserts a newline. In raw mode crossterm reports it as
     `KeyCode::Char('j')` with `CONTROL`. Add that arm next to line 223.
   - **Backslash then Enter**: if the character before the caret is `\`,
     Enter replaces it with a newline instead of submitting. Check this at the
     top of the plain `KeyCode::Enter` arm (line 237).
3. Do not request `REPORT_EVENT_TYPES` or `REPORT_ALL_KEYS_AS_ESCAPE_CODES`.
   The first makes terminals send release events; the second changes how
   plain text arrives.
4. Update the conversation hint string (`src/app/draw.rs:214`) from
   `Shift+Enter Newline` to `Shift+Enter or Ctrl+J Newline`.
5. Add to `BUILD.md`: inside tmux, Shift+Enter needs
   `set -s extended-keys on` (and `extended-keys-format csi-u` on tmux ≥ 3.5);
   otherwise use Ctrl+J.

**Deliverables.** The change; unit tests for the Ctrl+J and backslash rules
through `App::key`.

**Avoid.** Do not remap plain Enter to newline. Do not rely on
`supports_keyboard_enhancement` on Windows; it returns `false` there and the
console already reports Shift.

**Regression traps.**

- With DISAMBIGUATE on, Esc arrives without delay and Ctrl+letter arrives as
  CSI u. Crossterm decodes both to the same `KeyEvent`s as before; run the
  whole input test suite.
- Alt+Enter and Ctrl+Enter steer (`src/app/input.rs:233-235`); make sure the
  backslash rule runs only for plain Enter.

**Verify.** By hand in GNOME Terminal, Konsole, kitty, WezTerm, Alacritty,
tmux and Windows Terminal: Shift+Enter adds a line where the terminal
supports it; Ctrl+J and `\`+Enter always do. Record the matrix in
`docs/opencode-verification.md`.

---

## B10. Move the caret between lines before walking history

**Why.** Plain Up and Down always walk prompt history
(`src/app/input.rs:305-311`), and Down on a non-history draft opens the jobs
panel (`:297-302`). In a multi-line draft the caret cannot move to the line
above or below; pressing Up replaces the draft with a history entry. The
reference moves within the draft first and walks history only from the first
or last visual line (spec 02 §9.1).

**Instructions.**

1. Move `composer_lines` and `ComposerLayout` from `src/app/draw.rs:1171-1213`
   into `src/editor.rs` (make them `pub(crate)`), so the editor and the
   renderer share one wrapping rule. `draw.rs` imports them.
2. Record the composer's input width each frame: add
   `composer_width: usize` to `App`, set it in `render_conversation` to
   `usize::from(input.width)` (the `input` rect at `src/app/draw.rs:857-862`).
3. Add to `Editor`:

   ```rust
   /// Moves the caret one visual row up or down at `width`, keeping its
   /// column where the target row allows. Returns false at the first (up)
   /// or last (down) row, without moving.
   pub fn move_vertical(&mut self, down: bool, width: usize) -> bool
   ```

   Use `composer_lines(text, cursor, width)` to find the caret's row and
   column, pick the target row, then walk that row's graphemes accumulating
   display width until the column is reached; set `cursor` to that byte
   offset (on a grapheme boundary).
4. In `input.rs`, before the existing Up/Down arms (line 297), add:
   if modifiers are empty, the draft is not empty, and
   `editor.move_vertical(down, self.composer_width)` returns true, stop
   there. Only if it returns false fall through to the existing arms
   (queue recall, history, jobs panel).

**Deliverables.** `move_vertical` with unit tests (wrapped line, explicit
`\n`, wide CJK characters, caret at end, single-line draft returns false);
input tests: Up in a three-line draft moves the caret twice then recalls
history on the third press.

**Avoid.** Do not move by logical `\n` lines only; long wrapped lines must
move by visual row. Do not break `Ctrl+P`/`Ctrl+N`, which still walk history
directly (`src/app/input.rs:312-314`).

**Regression traps.** The `Up` on empty composer recalls the newest queued
prompt (`:305-308`); with an empty draft `move_vertical` is never consulted,
so that keeps working. Test it.

**Verify.** Tests above.

---

## B11. Add readline editing keys to the composer

**Why.** `Editor` (`src/editor.rs:18-131`) offers insert, backspace, delete,
left, right, home and end only. There is no word movement or kill command.

**Instructions.**

1. Add to `Editor`, all grapheme- and word-boundary safe (use
   `unicode_segmentation::UnicodeSegmentation::split_word_bound_indices`):
   `kill_to_line_end`, `kill_to_line_start`, `delete_word_before`,
   `move_word_left`, `move_word_right`, `delete_word_after`.
   Each returns `bool` (changed), like the existing methods.
2. Bind them in `src/app/input.rs` in the conversation arm, before the plain
   character arm:

   | Keys | Action |
   | --- | --- |
   | Ctrl+A | `home` (start of current line) |
   | Ctrl+E | `end` (end of current line) |
   | Ctrl+K | `kill_to_line_end` |
   | Ctrl+U | `kill_to_line_start` |
   | Ctrl+W, Alt+Backspace, Ctrl+Backspace | `delete_word_before` |
   | Alt+D, Ctrl+Delete | `delete_word_after` |
   | Alt+B, Ctrl+Left | `move_word_left` |
   | Alt+F, Ctrl+Right | `move_word_right` |

   Edits go through `self.edit(...)` so B1 saves them; moves go through
   `self.move_cursor(...)`.
3. Before binding, grep `src/app/input.rs` and `src/app.rs` for each
   combination and confirm it is unused. Today Ctrl+F (search), Ctrl+G (find
   next), Ctrl+O, Ctrl+P/N, Alt+P, Alt+E and Ctrl+C are taken; the table above
   avoids them.

**Deliverables.** Editor methods with unit tests; key tests; an update to the
help list (B17) and to `BUILD.md`'s key table.

**Avoid.** Do not add a kill ring or yank in this task. Do not bind Ctrl+D
(often "end of input" muscle memory).

**Regression traps.** Ctrl+Left/Right may arrive as `Left`/`Right` with
`CONTROL`; the plain Left arm at `src/app/input.rs:256-268` matches only with
empty modifiers, but check its guard. The plain Left on an empty draft goes
to the overview; Ctrl+Left must not.

**Verify.** Tests.

---

## B12. Stop Space from being swallowed

**Why.** With an empty draft, Space or Enter toggles the focused transcript
item (`src/app/input.rs:227-230`). If a group was focused earlier with
Ctrl+Up/Down, the first character a user types, a space, is eaten.

**Instructions.**

1. Remove `KeyCode::Char(' ')` from that arm. Enter alone toggles.
2. Clear the transcript focus (`self.transcript.clear_focus()`,
   `src/transcript.rs:502`) whenever a character is inserted into the
   composer, so a stale focus cannot capture a later Enter either.
3. Update any hint that mentions Space for disclosure.

**Deliverables.** The change; a test: focus a group, type a space, the draft
contains a space and the group did not toggle.

**Avoid.** Do not remove Enter's toggle; it is the keyboard path to expand a
group.

**Regression traps.** `keyboard_focus_selects_and_discloses_groups`
(`src/transcript.rs:2074`) calls `toggle_focused` directly, so it is
unaffected; add the new test beside it rather than changing it.

**Verify.** Tests.

---

## B13. Double Esc clears the draft

**Why.** Esc interrupts a running turn or returns to the parent
(`src/app/input.rs:244-255`). There is no keyboard way to clear a long draft
other than Ctrl+C, which is overloaded with interrupt and exit
(`ctrl_c`, `src/app.rs:857-896`). The reference clears on a double Esc.

**Instructions.**

1. Add `esc_armed: Option<Instant>` to `App`.
2. In the Esc arm, after the existing busy and parent cases (keep those
   first, unchanged): if the draft is not empty, then if `esc_armed` is within
   the last 800 ms, clear the draft through `self.edit(...)` and reset
   `esc_armed`; otherwise set `esc_armed = Some(Instant::now())` and set the
   notice `Esc again to clear the draft`.
3. Any other key resets `esc_armed` (next to `disarm_exit`,
   `src/app.rs:516`).

**Deliverables.** The change and tests: one Esc arms; two within 800 ms clear;
two 1 s apart do not; Esc while busy still interrupts and never clears.

**Avoid.** Do not clear on a single Esc. Do not let Esc clear while the
completion menu is open (`completion_key` consumes Esc first,
`src/app.rs:1228-1233`); test it.

**Regression traps.**
`escape_closes_search_then_interrupts_the_busy_root_without_editing_draft`
(`src/app.rs:4837`) must still pass.

**Verify.** Tests.

---

## B14. Add Linux-safe alternatives for function-key actions

**Why.** Core actions sit on F1-F12 (`src/app/input.rs:124-330`). On Linux,
GNOME Terminal takes F1 (help) and F10 (menu) by default, and many terminals
take F11 for fullscreen. Every F-key action needs a second way in.

**Instructions.** Keep every F-key binding. Add only these:

| Action | Existing | Add |
| --- | --- | --- |
| Help (F1) | `/help` | `?` when the draft is empty |
| Sessions (F2) | Left on empty draft, `/sessions` | nothing |
| Input requests (F4) | none | `/requests` local alias handled before classification (like `/review`, `src/app/operations.rs:122-124`) |
| Model picker (F10) | `/model`, Alt+P | nothing |
| Agent picker (F11) | `/agent`, Shift+Tab cycles | nothing |
| Jobs (F12) | ↓ on empty draft | nothing |
| Background a shell (Shift+F12) | none | Ctrl+B |

Update the hint strings in `src/app/draw.rs:178-220` and the help list (B17)
to show the non-F-key form first, e.g. `? Help` instead of `F1 Help`.

**Deliverables.** Bindings and tests for `?` on an empty and a non-empty draft
(non-empty inserts `?`), `/requests`, and Ctrl+B.

**Avoid.** Do not remove F-keys; Windows users rely on them. Do not bind
Ctrl+B to anything else: inside tmux the user may have to press it twice
(tmux's prefix); document that in `BUILD.md`.

**Regression traps.** `?` must not trigger inside Search, Export, Question,
or picker routes, which accept typed text.

**Verify.** Tests.

---

## B15. Answer permissions with the replies the request accepts

**Why.** `permission_key` (`src/app.rs:2161-2223`) maps `y` to
`PermissionReply::Once` and `n` to `Reject` (lines 2192-2196). Each
`PermissionRequest` carries `decisions`, the replies it accepts, and `save`,
the patterns an `Always` reply would remember
(OpenClient `crates/harness-api/src/interactions.rs:11-26`). Margarita reads
neither: `Always` is never offered, and a request that does not accept
`Once` fails in core (`crates/interactions/src/store.rs:895`). The route also
refuses all keys when the text does not fit (`permission_fits`,
`src/app/draw.rs:170-175`, hint "Enlarge terminal to review this request" at
line 217); there is no scrolling.

**Instructions.**

1. Add a small view-model, `PermissionChoice { reply: PermissionReply, label: String, key: char }`,
   built from `request.decisions` in this order, only for replies present:
   - `Once` → label `Yes`, key `y`
   - `Always` → label `Yes, and don't ask again` plus, if `save` is not
     empty, ` for: ` and the patterns joined with `, `; key `a`
   - `Reject` → label `No`, key `n`
2. Keep the selected choice index in `Route::Permission` (change the variant
   to hold a struct with the view, the selection and a scroll offset).
3. Keys: ↑/↓ move the selection; Enter sends the selected reply; the letter
   keys send their reply directly; `1`-`3` select and send by position;
   PgUp/PgDn scroll the body; Esc dismisses (presentation only, as today,
   `src/app.rs:2167-2175`).
4. Rendering (keep today's look, no restyle): body text at the top, scrolled
   by the offset; the choices as `> 1. Yes` / `  2. …` lines at the bottom,
   always visible; hint line `↑/↓ Select   Enter Confirm   PgUp/PgDn Scroll   Esc Back`.
   Remove `permission_fits` and the "Enlarge terminal" message.
5. Keep the stale-request check (lines 2198-2207) before sending.

**Deliverables.** The change; tests: a request with `[Once, Always, Reject]`
shows three choices and `a` sends `Always`; a request with only
`[Once, Reject]` (the shape in `src/requests.rs:454`) shows two and `a` does
nothing; a 200-line message at 40x12 can still be answered.

**Avoid.** Do not offer a reply that is not in `decisions`. Do not add a
"reject with message" option (see A, "Not tasks").

**Regression traps.**
`refusing_a_permission_targets_the_exact_request_without_a_prompt`,
`f4_lists_a_child_permission_and_dismissal_is_per_instance` and
`pending_permission_never_replaces_a_typed_draft` must pass unchanged.

**Verify.** Tests; 40x12 capture attached to the PR.

---

## B16. Fix @ mention acceptance, lookup and errors

**Why.** Three problems in the `@` flow:

- Accepting rewrites the whole draft and leaves the caret at the end
  (`completion_key`, `src/app.rs:1236-1243`: `*editor = Editor::new();
  editor.insert(&insert)`). A mention typed mid-draft throws the caret to the
  end.
- Every changed query spawns a server `find_files` request immediately
  (`request_mention_files`, `src/app.rs:1170-1213`); typing a path fires one
  request per keystroke.
- A failed lookup is turned into an empty list (`_ => Vec::new()`,
  `src/app.rs:1208-1210`), so the user cannot tell "no match" from "search
  failed".

**Instructions.**

1. Add `cursor: usize` to `completion::Item` (`src/completion.rs:12-17`).
   For mention items set it to `before.len() + token.len() + spacer.len()`;
   for slash items set it to `insert.len()`. In `completion_key`, after
   inserting, set the caret to `item.cursor`. Add
   `Editor::set_cursor(&mut self, at: usize)` that snaps to the nearest
   grapheme boundary at or before `at`.
2. Debounce lookups by 120 ms. Store the `AbortHandle` returned by
   `effects.spawn` in `App` (`mention_lookup: Option<tokio::task::AbortHandle>`).
   Before spawning a new lookup, abort the previous one. Inside the task,
   `tokio::time::sleep(Duration::from_millis(120)).await` before calling
   `find_files`. This depends on B4 (aborted tasks report `is_cancelled`).
3. Change `Completion::MentionFiles` to carry
   `result: Result<Vec<FsEntry>, String>`. On error, store the message in
   `mention_error: Option<(String, String)>` (query, message).
4. In `mention_items`, append one non-selectable row when the lookup for the
   current query is still pending (`Searching files…`) or failed
   (`File search failed: <message>`). Give `Item` a `selectable: bool`;
   `completion_key` skips non-selectable rows when moving and accepting.

**Deliverables.** The change; tests: accepting `@sr` in `fix @sr now` gives
`fix @src/ now` (or the token form `mention_token` produces) with the caret
right after the inserted token; three quick query changes produce one
server request; a failing lookup shows the failure row.

**Avoid.** Do not query the server for an empty query (kept from today,
`src/app.rs:1186`). Do not cache results across locations.

**Regression traps.**
`completion::tests::a_typed_reference_offers_agents_then_server_files`
(`src/completion.rs:150`) and the unresolved-reference send refusal in
`dispatch_prompt` (`src/app/operations.rs:559-563`) must keep passing.

**Verify.** Tests.

---

## B17. Generate the help list from the command registry

**Why.** The help screen is a hand-written string (`src/app/draw.rs:143-145`).
Completion uses `client_core::LocalCommand::ALL` (`src/completion.rs:29-32`).
The two lists can drift, and B11 and B14 add keys the string does not know.

**Instructions.**

1. Add `src/help.rs` with `pub fn rows(server: &[CommandInfo]) -> Vec<(String, String)>`
   returning `(label, description)` pairs: every `LocalCommand::ALL` entry
   as `/name`, then server commands (same filter as `completion::items`),
   then the two syntax rows `!<command>` and `//<text>` with today's
   descriptions, then a keys section built from a static table that lists
   every binding from `src/app/input.rs` (including B9, B11, B13, B14).
2. Render `Route::Help` from these rows with today's plain style (two
   columns: label padded to the longest label + 3, then description).
3. Add a test that every `LocalCommand::ALL` name appears in the rows.

**Deliverables.** `help.rs`, the render change, the test.

**Avoid.** Do not restyle help here; C3 moves it into the overlay.

**Regression traps.** Help scrolls? Today it does not; with more rows it may
overflow at small sizes. Add ↑/↓ scrolling with a clamped offset.

**Verify.** Test; 80x24 capture.

---

## B18. Stop the transcript from jumping

**Why.** Two rows appear and disappear with server state, shifting the whole
transcript:

- The throbber's slot. `render_tail` reserves two rows only while
  `self.activity` is `Some` (`src/transcript.rs:706-707`), and
  `activity_facts` returns `None` whenever the session is not
  `Busy`/`Retry` (`src/app/draw.rs:905-910`), including the brief idle the
  server reports between agent steps. `TURN_IDLE_GRACE`
  (`src/app.rs:575`) only decides whether the timer restarts; it does not
  keep the row.
- The notice row. Its height is `u16::from(has_notice)`
  (`src/app/draw.rs:803`, `:816`), and notices retire after 3.5 s or 8 s
  (`src/app.rs:580-581`).

**Instructions.**

1. Throbber slot: in `activity_facts`, when the session is not busy but
   `self.idle_since` is within `TURN_IDLE_GRACE` and `activity_started` is
   `Some`, return the same `Facts` as during the turn (same start time and
   seed). The row stays, and the timer keeps running. Only after the grace
   period does it return `None`. (Workstream C2-07 later replaces that `None`
   with a done line.)
2. Make sure `activity_redraw` (`src/app.rs:1281-1297`) keeps returning a
   wake-up during the grace period so the row's elapsed time keeps updating
   and the row disappears on time.
3. Notice row: reserve it whenever the conversation area is at least 8 rows
   tall: `Constraint::Length(if area.height >= 8 { 1 } else { u16::from(has_notice) })`.
   Paint an empty row when there is nothing to say.

**Deliverables.** The change; tests that paint a conversation, set and clear
a notice, and assert that the transcript's last painted line is on the same
screen row in both frames; a test that a 2 s idle gap keeps the throbber row
(and a 4 s gap removes it).

**Avoid.** Do not reserve the throbber rows permanently in this task; that
would waste two rows when idle. C2-07 decides the final behaviour.

**Regression traps.**
`running_marker_has_a_state_verb_and_scrolls_away_with_history`
(`src/transcript.rs:1824`) and `footer_stays_one_row_and_degrades_without_overflow`
(`src/app/draw.rs:1498`) must pass. The size-matrix test may need its
expected geometry updated for the reserved notice row; update the expected
numbers, not the assertion logic, and say so in the commit.

**Verify.** Tests.

---

## B19. Stop re-parsing a whole streaming message on every update

**Why.** A streaming assistant row changes `content_rev` on every delta, so
`row_lines` (`src/transcript.rs:957-1040`) misses its layout cache and
`content_lines` (`:1044-1152`) re-runs `markdown::render` over the whole
message (`:1063`) and re-wraps it. A long reply costs work proportional to
its length on every delta: quadratic over the stream.

**Instructions.**

1. Add a single-entry streaming cache to `TranscriptView`:

   ```rust
   struct StreamPrefix {
       id: PresentationId,
       width: u16,
       detailed: bool,
       prefix_len: usize,           // bytes of source covered
       prefix_hash: u64,            // hash of source[..prefix_len]
       lines: Arc<[LayoutLine]>,    // wrapped lines of the prefix, without the leading blank row
   }
   ```

2. In `content_lines`, for `ItemKind::AssistantText` only: find the stable
   split point in the sanitized source: the byte offset just after the last
   `"\n\n"` that is not inside a fenced code block (count lines starting with
   three backticks or three tildes; an odd count means you are inside a
   fence). If the split is at least 2 KB into the text:
   - If the cache matches (`id`, `width`, `detailed`, and the hash of
     `source[..split]` equals `prefix_hash`), reuse `lines`.
   - Otherwise render and wrap the prefix alone (the same calls as today,
     with the `● ` marker) and store it.
   - Render and wrap the tail (`source[split..]`) without a marker (use
     `Some("  ")`-equivalent continuation indent so it lines up), shift each
     tail line's `start` by `split`, and append.
3. Messages under 2 KB keep today's path unchanged.

**Deliverables.** The change; tests: rendering a 30 KB message in 300
increments produces exactly the same final lines as rendering it once; a
fence split across the boundary is never cut; an ignored benchmark showing
per-delta time stays flat as the message grows.

**Avoid.** Do not cache by `content_rev`; it changes every delta. Do not
split inside a list item's continuation (a blank line followed by an
indented line belongs to the same list); if the line after the split point
starts with whitespace, move the split back to the previous candidate.

**Regression traps.** `wrap_text`'s word-wrap rule depends on the marker being
exactly `"● "` (`src/transcript.rs:1391`); the tail is wrapped without a
marker, so check that tail words still wrap at word boundaries (pass the
continuation indent through the same code path and extend the condition to
include it). The reading anchor uses `LayoutLine.start` byte offsets; shifted
offsets must stay strictly increasing.

**Verify.** Tests and benchmark.

---

## B20. Keep benign diagnostics out of red notices

**Why.** Any new `last_error` becomes the notice (`retire_notice`,
`src/app.rs:933-962`). `"unrecognized server event"` is set for an unknown
event type (OpenClient `runtime/src/supervisor/events.rs:130-137`) and shows
as a notice during an ordinary prompt. The notice is coloured red by keyword
matching (`src/app/draw.rs:999-1007`), so any message containing "error" or
"unavailable" turns red whether or not it is one.

**Instructions.**

1. In `retire_notice`, skip `last_error` values equal to
   `"unrecognized server event"`. After A2 lands this value never appears;
   keep the check until A9 and then remove it in the pin-bump commit.
2. Replace keyword-based tone with an explicit one: change `notice` from
   `String` to a small struct `Notice { text: String, tone: Tone }` with
   `Tone::{Info, Error}`, and add `fn info(&mut self, text)` /
   `fn error(&mut self, text)` helpers. Update every `self.notice = ...`
   assignment (grep for `self.notice =` and `app.notice =`; there are about 68 across
   `src/app.rs` and `src/app/*.rs`; set `Error` for results of `Err(...)`
   and `last_error`, `Info` otherwise). Keep `notice_remaining`'s longer
   lifetime for `Error`.
3. `render_notice` uses `tone` instead of keyword matching.

**Deliverables.** The change; tests: "No errors found" style info text is not
red; a failed operation's notice is red; the unrecognized-event text is not
shown.

**Avoid.** Do not change any notice wording in this task.

**Regression traps.** `EXIT_HINT` comparisons (`src/app.rs:900`) compare the
notice text; update them to compare `notice.text`.

**Verify.** Tests.
