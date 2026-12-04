# Margarita / marg-rs: Ratatui implementation reference

**28 November 2026** · Companion to `tui-interface-reference.md`  
**Target:** a Rust fullscreen terminal frontend for OpenCode **v2**, consuming the shared Sandcat client-core/runtime rather than recreating a second OpenCode client.  
**Scope:** how to construct every surface in the first document; data ownership, rendering, interaction, lifecycle, performance, failure handling and testing. This is an engineering specification, not a visual redesign or a claim that the proposed modules already exist.

## 1. The architectural decision

The central decision is to build an **application-owned fullscreen transcript with a virtualized, variable-height layout**, rather than print the conversation into native terminal scrollback or create a giant Ratatui `Paragraph`. The first document's §§3–14 describe the desired presentation and §§18–19 describe interaction guarantees. This document specifies their implementation. Keep the terminal background inherited, ordinary transcript borderless, composer pinned, and optional diff panel beside the conversation on sufficiently wide terminals. The left-arrow session overview is a separate route, not another permanent sidebar. A shell/task inspector and a child-agent transcript are not the root-session overview.

Ratatui is a cell renderer and widget toolkit. It does not give us OpenTUI's reactive component tree, variable-height scrolling DOM-like structure, layout measurement lifecycle, keyboard focus hierarchy, rich-text parser, async requests, session synchronization, background process management, accessibility semantics, or a text editor simply by installing it. It provides useful primitives: `Terminal`, `Frame`, `Buffer`, `Rect`, `Layout`, `Constraint`, `Text`, `Line`, `Span`, `Style`, `Widget`, `StatefulWidget`, `Paragraph`, `List`, `Table`, `Clear`, `Scrollbar`, a backend and a testing backend. Use those where their semantics fit. Build the missing application logic explicitly.

Ratatui's normal frame draws the target screen into a cell buffer, compares it with the previous buffer and sends changed cells to the backend. That reduces terminal I/O; it does **not** prevent you from parsing 500,000 tokens, wrapping 100,000 lines, cloning an entire session or allocating a huge `Text` before each frame. The application must bound those operations itself. The target cost of a normal repaint is related to visible terminal cells, changed content, and a small surrounding layout window, not total accumulated messages or model context length. `Terminal::draw`, viewport modes and resize behavior are documented in [R1]; `Paragraph` uses a `u16` scroll argument [R2]. Do not represent an arbitrary transcript's absolute line number with `u16` or render it with `.scroll((offset as u16, 0))`.

OpenAI's current Codex main branch is more useful as a reference than older articles about its original inline composer. It contains separate history cells, active/live cells, native history, owned transcript rendering, reflow, app-server thread routing, bottom views and an explicit frame requester. OpenCode v2's `packages/tui` implements tail-first mounting, stable keys, history backfill, grouping and restoration of scroll anchors. We should learn from both, not port either application wholesale. The previous document's observed Claude Code 2.1.330 transcript is our presentation reference, not evidence of Claude Code's internal implementation.

### 1.1 Non-negotiable invariants

1. One protocol authority: the shared runtime/client-core. No independent TUI SSE connection, HTTP session client, replicated inbox or database writer merely to implement a UI feature.
2. Separate the server's canonical state, the local presentation projection and ephemeral screen state. Never treat a green dot or optimistic draft as proof an action succeeded.
3. Keep stable identity for each server, project, root session, child session, message, part, tool invocation, shell job, question and request. Session IDs alone are not globally unique across remote servers.
4. Render and input handling are independent of network latency and command duration. No synchronous Git command, disk walk, clipboard command, HTTP request or syntax parser over unbounded input in the draw closure.
5. Scrolling away from live output is respected until the user returns. Changing panel widths, disclosure state, terminal height or receiving history pages must preserve the user's semantic reading position.
6. A draft remains editable or recoverable through overlays, remote navigation, questions, reconnect, session switching and failed submission. Inspecting a tool never interrupts it. Interrupting a turn never silently cancels its persistent goal or unrelated sessions.
7. Compactness is a rendering policy, never destructive data loss. Full details remain obtainable to the extent the runtime/server actually retains them. Missing or evicted output is labeled, never fabricated.
8. Every component must behave in a narrow terminal, with no mouse, with animations disabled and in Windows Terminal and common Linux terminal emulators. No dependency on particular glyph width, color theme, fancy image protocol or key-enhancement feature for essential operation.

### 1.2 Source verification and limitations

This specification reuses the actual first Markdown document, including its ten screenshot inventory and source list. I rechecked the public Ratatui docs (docs.rs rendered 0.30.2), Crossterm docs (0.29.0), Claude interactive-mode docs, Codex `main` and OpenCode `dev` paths listed in §24. These are moving references, not immutable commit pins; pin the revision when implementation begins. The named shared Sandcat APIs in this document are **conceptual contracts** (or historical names from the first document's context), not a verified current Sandcat source audit. No current private-tree interface was established in this research; check the exact crate exports, types, methods and capability support before implementation. If a capability is absent, add it to the shared core once or expose the limitation in the UI; do not invent an endpoint. The code snippets are original Rust-like sketches, not compiled patches. Timing values, breakpoints, budgets and default bindings below are proposed defaults, not measured claims about Claude Code, Codex, OpenCode or Sandcat. Confirm the lockfile/API versions when integrating. Follow the [Google Rust Style Guide](https://google.github.io/styleguide/rust/) and keep it linked in `docs/AGENTS.md` for a new Rust project.

## 2. Which parts Ratatui handles, and which parts we own

| Surface | Ratatui primitive | Required marg-rs implementation |
|---|---|---|
| Whole terminal | `Terminal<CrosstermBackend<_>>`, `Frame` | Terminal lifecycle, input broker, scheduling, restoration, capability policy |
| Main layout | `Rect`, `Layout`, `Constraint` | Responsive breakpoint policy, measured footer, focus, divider, allocation of scarce space |
| Transcript | `Buffer`, `Line`, `Span`, custom widget | Semantic block projection, measurement, variable-height virtual scrolling, cache, search, selection, anchors |
| User bands / assistant prose | Styled lines, buffer styles | Markdown block parser, hanging indents, cell wrapping, attachment spans |
| Tool summaries | Custom line renderer | Grouping, lifecycle, count semantics, failure promotion, disclosure |
| Write / edit diff | Styled cell rows | Typed patch model, syntax parsing, preview budget, gutters, hunks, change provenance |
| Diff panel | Split rectangle, list-like widget | Diff scopes, file selection, pane resizing, independently virtualized body, refresh and review |
| Composer | Custom widget or compatible text-area widget | Unicode editing, visual cursor, history, draft admission, attachment ranges, command completion, queue/steer |
| Footer | Custom line composition | View stack, focus ownership, hint priority, dynamic height, status/state semantics |
| Task manager | `List` or custom row renderer | Jobs, capabilities, focus, filtering, status refresh, routing to detail |
| Shell output | Custom virtualized log widget | Retained log, ANSI sanitization, partial lines, carriage returns, output pagination, follow mode |
| Child transcript | Same transcript widget | Different session identity, parent/child navigation, scope and return state |
| Projects overview | `Table`/custom virtual row renderer | Remote grouping, filters, stable selection, pagination, new-session composer, route state |
| Question/approval | Selection widget, forms drawn manually | Request identity, reply state, validation, prompt priority, permission scope, recovery |
| Settings | Lists/tabs/custom form | Precedence, schemas, explicit save/apply, persistence, secrets handling |
| Search/command palette | `Clear`, lists, small text field | Action registry, matching, completion ranges, async search and generation checks |
| Animation | Styled symbols and timed frame redraw | Monotonic time, deadlines, coalescing, stable footprint and reduced-motion option |
| Clipboard / images | None intrinsically | OS clipboard, optional OSC 52 and graphics capabilities, attachment transfer semantics |

Do not generalize all these into a homemade retained-mode UI framework. Ratatui widgets can be small stateless render functions receiving view state. `StatefulWidget` helps for localized selection and scrolling, but it is not the application's business logic store. Explicit typed modules, shared text/layout helpers and a reducer are sufficient. [R3]

## 3. Crate and module boundaries

The architecture should resemble the following. Names are proposals, not instructions to rename the existing Sandcat crates. Prefer a single binary crate plus a small pure presentation library until an independent consumer demonstrates genuine sharing value; do not turn every widget into its own crate.

```text
shared workspace (owned by Sandcat/shared client project)
  identity / protocol abstractions
  runtime / server supervision / session state / persistence
  client-core / client coordinator / commands / view snapshots

marg-rs
  src/main.rs                 bootstrap only
  src/terminal/               terminal lifecycle, input, clipboard, capabilities
  src/app/                    route, reducer, effects, scheduling, focus
  src/bridge/                 adapter to actual shared client API
  src/session/                per-session UI state and projections
  src/transcript/             semantic blocks, grouping, layout, anchors, cache
  src/text/                   graphemes, wrapping, styled runs, markdown, highlighting
  src/composer/               editor, attachment markers, queue and history UX
  src/bottom/                 bottom layout, view stack, hints, questions, permissions
  src/tasks/                  task list and shell inspector
  src/diff/                   shared diff model adapter, presentation, viewer
  src/overview/               projects, root sessions, new session
  src/commands/               action registry, keymap, completion
  src/config/                 UI-only preferences and shared-config adapter
  src/theme/                  semantic roles and terminal palette
  src/testing/                deterministic fake clock/fixtures/test backend (or tests/)
```

The **bridge** is the only layer translating shared-core structures into frontend inputs. It is not a replacement for the runtime. Subscribe to the core's authoritative updates and read immutable snapshots or owned deltas. If the shared core gives only whole snapshots, use cheap revision-based comparisons for now, then request typed deltas when proven necessary; do not create a hidden parallel event reducer that disagrees with Sandcat. If the core has asynchronous command admission, consume its acceptance/rejection/pending model. Do not use a success return from an async method as proof the server has committed a message.

### 3.1 Ownership table

| State | Owner | Examples |
|---|---|---|
| Server/remote connections | Shared runtime | Epoch, connection status, auth, discovered capabilities, reconnection |
| Canonical session model | Shared client | Messages, ordered parts, tool states, requests, inbox, child links, context usage |
| Durable command/draft disposition | Shared client, where supported | Accepted/rejected/unknown, pending prompt reconciliation, persisted draft revisions |
| Shared diff truth | Shared core or server adapter | Scope, path identity, revision, available patches, baseline |
| Projection | Frontend | Transcript blocks, group summaries, status strings, preview plans |
| Per-session presentation | Frontend | Scroll anchor, disclosure overrides, diff selection/width, focus, task inspection return state |
| Local editor interaction | Frontend | Cursor/selection/undo/completion; draft text is handed to shared durable model at appropriate boundaries |
| Terminal/process state | Frontend | Raw mode, alternate screen, mouse capture, focused window, frame deadlines |
| Preferences | Explicit owner | UI theme and keybindings local; server rules/model defaults edited through correct scoped shared API |

Do not make `App` the place every subsystem stores mutable data. The top-level reducer should dispatch to focused modules and coordinate effects. A good rule: a transcript row never knows how to POST a permission reply; a permission view never knows how to fetch historical pages; a palette never knows how the terminal restores cooked mode.

### 3.2 Proposed identity and state shape

```rust
// Illustrative, map to existing shared identity types rather than reintroducing them.
struct ViewKey { server: ServerKey, session: SessionKey }
struct SessionUi {
    transcript: TranscriptProjection,
    viewport: TranscriptViewport,
    disclosure: DisclosureState,
    composer: ComposerState,
    diff: DiffUiState,
    bottom: BottomState,
    revision_seen: Revision,
}
enum Route { Overview, Session(ViewKey) }
struct App {
    route: Route,
    sessions: SessionUiCache,
    overview: OverviewState,
    focus: FocusOwner,
    theme: Theme,
    frame: FrameScheduler,
}
```

Use the runtime's composite session and server key rather than strings. Include a connection generation in in-flight request correlation (not necessarily in the stable identity of the stored session). A remote reconnect should not lose the session's anchor, but a late response from an old connection must not overwrite a fresh state. `SessionUiCache` retains drafts and semantic anchors separately from large parsed/wrapped render caches. Hidden session views can evict expensive presentation data while remaining subscribed to small status changes.

## 4. Terminal lifecycle and the event loop

### 4.1 Fullscreen first

Use Crossterm with Ratatui's fullscreen viewport and the alternate screen. Start with raw mode and alternate screen, then negotiate optional mouse capture, bracketed paste, focus reporting and keyboard enhancement. Record every successfully enabled feature so partial initialization can unwind correctly. Hide the cursor except while a text field owns it. On exit, leave alternate screen, restore cursor, disable mouse/focus/paste/keyboard modes you enabled, and restore raw mode. Panic paths should restore the terminal before printing diagnostics. On Unix support suspend/resume if the terminal lifecycle can be safely handed back; on Windows support Ctrl+C and terminal close semantics as far as the backend allows. Test failed initialization and non-TTY startup. A hard kill cannot be guaranteed to execute cleanup.

Avoid writing arbitrary logs, panic messages or child stdout into the terminal while fullscreen is active. Use a file or structured logger. Restore before invoking a real external editor or pager; pause terminal input, release modes, run child with intended stdio, reinitialize, invalidate previous buffer and redraw. Do not spawn an external editor with the current local working directory when it is meant to edit a remote project path without a clear transfer mechanism.

Ratatui supports inline viewports and insertion above the viewport [R1]. Codex has a custom terminal/history integration [X3]. Native scrollback is attractive for host copy and terminal search, but it is a poor default for the mutable, in-place expandable transcript with live diff sidebar we want. It complicates reflow, selection, history backfill and replacing old groups. Consider a later plain/raw export or optional inline mode after the fullscreen path is reliable. Never interleave native scrolling with a supposed fullscreen virtual viewport.

### 4.2 Input and concurrency

Use one event source for terminal input. Crossterm prohibits mixing `EventStream` with `read`/`poll` or calling those from different threads [R4]. Choose the stream with its feature enabled under Tokio, or use one dedicated blocking input thread feeding a channel; not both. Normalize key press, repeat and release; don't submit again on release. Treat paste events as a single insertion, not a series of slash commands or Enter keys. Normalize mouse wheel, click, drag, focus and resize. Maintain a single stdout writer/terminal owner; workers never draw.

Prefer a straightforward actor/reducer loop. Independent tasks can fetch history, parse syntax, compute patches, write config or listen to the shared runtime, but their results carry an identity and revision. The foreground loop owns UI state, services input, updates models and paints. Do not block on a network command while holding a view lock. A bounded expensive-work queue and cancellation tokens are enough; do not spawn a worker per token or per tool event.

```rust
// Pseudocode. Effects go to existing core and worker APIs.
loop {
    let event = wait_for_input_core_update_worker_or_deadline().await;
    let outcome = app.reduce(event);
    dispatch_effects(outcome.effects);
    scheduler.request(outcome.damage, outcome.deadlines);
    // Drain only a bounded amount of queued work before servicing input and drawing.
    drain_ready_events_with_fairness(&mut app, &mut scheduler);
    if scheduler.is_due(now()) {
        let prepared = app.prepare_visible_frame(terminal.size()?, now());
        terminal.draw(|frame| prepared.paint(frame))?;
        app.commit_presented_frame(prepared.presentation_receipt());
    }
    if app.should_exit() { break; }
}
```

This is not a license to run expensive preparation synchronously. `prepare_visible_frame` selects cached layout and performs small bounded work; unavailable layouts have a local loading/fallback presentation and schedule completion. Effects triggered by presentation (e.g. mark a hint seen) are committed after a successful draw, not on merely constructing a frame. Codex's `PreparedConversation`/`PaintedConversation` separation in its owned transcript path is a useful reference [X4].

### 4.3 Coalescing without losing events

There are two separate queues: domain changes and redraw requests. Coalesce redraw requests aggressively. Coalesce only *replaceable* data updates (latest token count, last-known progress sample, latest immutable snapshot revision) when their semantics allow it. Do not drop lifecycle transitions, shell completion, permission requests, command results, ordered message chunks or errors. If a queue is full, the shared core needs backpressure/replay/resync semantics, not a UI that silently forgets an event. A wake channel of size one or equivalent atomic dirty flag plus notification prevents a backlog of redundant frames. Codex uses an explicit `FrameRequester` and a bounded draw signal channel [X3, X5].

Prioritize input fairly; do not drain the entire server event stream before reading keys. A background session generating many tokens must not monopolize the selected session's composer. Avoid unconditional broadcast of every update to every renderer. Only the active session's changed blocks require display projection; update overview counts and relevant pending-input badges cheaply for others. Correlate worker results with `(view_key, content_revision, layout_key, generation)` and discard stale results rather than allowing delayed highlighting from an old width or old session to repaint the current one.

## 5. Frame scheduler and animation system

### 5.1 Draw on change, not on a constant high-frequency loop

A frame is requested for input that changes the view, incoming visible content, terminal resize, overlay transition, task/status transition, or an animation deadline. An idle session has no reason to redraw 60 times per second. Keep dirty causes for debugging and avoid recomputing unrelated projections for an animation. Use `Instant`/monotonic time for durations; wall clock for historical completion time. The scheduler computes the earliest next deadline for *visible* effects, then uses a resettable sleep or equivalent. Drawing uses one captured `now` for the frame. Late animation frames are skipped, not replayed to catch up.

Proposed starting cadences: spinner 100–150 ms; elapsed-time/age labels at their next displayed-unit boundary, usually one second during activity and less frequently for old sessions; streaming display coalesced at roughly 16–33 ms when visible and input remains responsive. These are knobs, not benchmarks. A low-rate remote connection or expensive terminal may warrant slower paint. Input should trigger a timely frame even if the spinner deadline is far away. Support `animations=false` and optionally reduced effects when the terminal is unfocused. Turning animation off must still show running states and timers that matter.

### 5.2 Exact semantics of visible motion

| Surface | Motion rule | State change rule |
|---|---|---|
| Live assistant activity | Cycle one fixed-width symbol; optional stable verb per turn | Stop when runtime reports no active turn or waiting on a question; do not infer from token silence |
| Running tool | Spinner or hollow dot in same gutter as final bullet | Replace glyph when lifecycle terminal state arrives; count and label retain same identity |
| Grouped exploration | Count and wording update as members arrive; at most one group activity mark | Freeze when sealed; late member results still update same group |
| Foreground shell | Running symbol plus elapsed; bounded live tail if useful | Transition to background only on acknowledgement/authoritative state |
| Background shell | Quiet fixed footer count; spinner only in visible task view or selected live row | Emit one completion record with actual exit status, not per timer tick |
| Root overview row | Active indicator, age; needs-input distinct | Update state, selection stays by key, avoid reordering on each tick |
| Child agent | Active mark in parent summary; own spinner in child transcript | Completion report appears at original link/result position as appropriate, no duplicate parent prose |
| Scroll hint | Appear/disappear based on viewport and unseen events | No blinking banner, no push of prompt position unless allocated row changes |
| Selection/completion menu | Immediate selection change | No spring/sliding animation; terminal rows are discrete |
| Toast | Optional timed disappearance | Errors requiring action do not expire silently |

Do not animate every letter of the transcript, animate insertion by growing blank space, or continuously reorder tools as states change. That is the wrong kind of motion for a terminal. Claude's screenshots establish an activity symbol, playful verb, timer and quiet completion mark, not their exact animation algorithm. Codex's status indicator is a reference for drawing time-dependent effects and requesting frames [X6]. Use a deterministic clock in tests: `frame_index = elapsed / period % glyphs.len()`; choose a spinner glyph set of verified one-cell symbols plus ASCII fallback. The timer lives in state/derived display, never in the transcript document itself. Historical turn completion freezes its elapsed duration and clock time. A long-running shell remaining after the turn is independent of that turn's stopped spinner.

### 5.3 Live tail and completion handling

Streaming Markdown should append logical data immediately, but publish visible text at the next frame. Commit stable blocks as their boundaries become known. Keep the last incomplete paragraph or fence mutable, and only relayout that block (plus a predecessor if necessary for a Markdown construct). If the server later provides a final canonical message, reconcile by ID, replace inconsistent text, and preserve anchor offsets where possible. No artificial typewriter reveal that delays actual output; the animation is the work indicator, not fake writing. A short assistant message followed by a tool must still appear; flush the pending text block at the correct ordering boundary. Do not hide a final message because the active-cell slot changed.

## 6. Responsive layout: measure, allocate, then paint

All dimensions are terminal **cells**. Font pixels, window DPI and monitor size are irrelevant to the layout solver. Use the terminal's reported `Rect`; use saturating arithmetic and checked operations for rectangles. Avoid lots of nested equal-percentage `Layout`s. The session needs only one horizontal split and several explicitly measured vertical regions.

```text
root = full frame area
  conversation rectangle             optional diff rectangle
    transcript                       file list/title
    conditional jump-to-tail row      hunk viewport
    active status notices             pane hints
    bottom view (composer or sheet)
    persistent compact status/hints
  optional centered modal above the active route
```

The bottom stack belongs to the conversation column, not across an open diff panel. This keeps focus and copy boundaries obvious. The first document leaves some placement details as design recommendations; this implementation chooses a conversation-local footer. At narrow width the diff becomes a full view with its own footer. This means a session's draft remains in state even when its composer is not drawn.

### 6.1 Responsive policy (initial defaults)

Use constraints rather than magic device names. Start with minimum transcript content width 72 cells (excluding gutters) for split mode and minimum diff width 36, divider 1, and allow user width adjustment. Auto-open the diff panel in fullscreen when it can fit comfortably, e.g. at 120 columns with those minima; choose roughly 32–40% width clamped to valid ranges. Below that, preserve the transcript and collapse the side pane to a `/diff` full-screen route or panel view. At around 80–100 columns there is still a functional conversation with full-width composer. On even narrower terminals hide optional counters, secondary hints and mascot first, not the cursor, primary request or interrupt hint. At fewer than ~12 rows use a compact view with minimal transcript and access to focused editor/detail; at pathological sizes display a single truthful resize hint and keep input recovery working. These thresholds are proposed and should be tuned from actual screenshots, not exact Claude behavior.

Remember `DiffVisibilityPreference::{Auto, Shown, Hidden}` separately from `effective_visibility`. A user explicitly closing the panel should not have it immediately reopen on the next frame or file change. If width becomes insufficient, temporarily hide even `Shown`, keep selection and restore when size permits; show a concise access hint. Hysteresis of a few columns can prevent flicker while resizing, but avoid a persistent dependency on last-frame dimensions that produces different behavior after startup. Divider drag clamps widths, avoids changing the opposite pane's data, and triggers layout generation only if the effective width changes. Keyboard resize available while pane/divider focused.

### 6.2 Footer allocation algorithm

1. Decide active route, effective diff visibility and conversation rectangle.
2. Derive `BottomPresentation` from current view stack, composer/draft, active requests, task state and available width. Compute wrapped heights with the same text layout functions used for paint.
3. Reserve a mandatory hint/status row if height permits; combine two optional rows only when enabled and useful.
4. Measure the active bottom view. For ordinary composer, reserve top/bottom rules plus 1..N visible editor lines; cap editor content to e.g. 25% of conversation height with a minimum of one row, scroll within it. Attachments, queue previews, autocomplete and notices each have separate bounded budgets. For a question or shell sheet, cap at roughly half the conversation when there is sufficient room; promote to full-body detail if the minimum usable content does not fit.
5. Allocate remaining height to transcript, then optional fixed jump indicator row or overlay within a reserved strip. Do not dynamically overwrite a code line with an opaque pill; if overlay is preferred, reserve one row near bottom while scrolled up.
6. Compute transcript viewport from semantic scroll mode and allocated height, restoring anchor after changes. Lay out diff independently. Paint panels, then overlays, then set the cursor only for focused editable field. Publish hit-test regions from the exact presented geometry.

Measure and paint must use the same width, indentation, trim policy, wrapping and expansion state. A `Paragraph::wrap` measurement that differs from custom text clipping leads to off-by-one footer movement. Do not reserve invisible rows for empty task counters, messages or status updates. Maintain a layout snapshot for mouse hit-testing; if a resize invalidates it, ignore positional events until a new frame or map them using the last compatible geometry. Never compute hit locations from raw terminal pixels.

### 6.3 Main frame renderer

Implement a small `SessionFramePlan { conversation, transcript, composer_or_sheet, footer, diff, popup, cursor, hits }`. Build from immutable/prepared inputs and pass it to pure painters. `Frame::render_widget` for small stock widgets; custom `Widget`/direct `Buffer` painting for virtualized rows. Do not use `Clear` on the whole frame; clear only overlay areas where stale symbols need removal. Ratatui resets its next buffer in the normal frame lifecycle; draw each visible region's expected content, even if no semantic changes, but reuse expensive preparation. Full-width user-band background and diff backgrounds require painting spaces to the end of the designated rectangle; style spans alone do not color unused cells. Preserve inherited background everywhere else. On resize Ratatui invalidates prior buffer; treat a full terminal repaint as normal, not a reason to reset scroll or editor.

## 7. Transcript storage and semantic projection

### 7.1 Do not store the transcript as an array of rendered strings

The canonical history is messages with typed parts and tool invocation lifecycles, not lines. A logical transcript entry can be a two-row user message at 120 columns and a six-row one at 50; a collapsed group can represent 40 calls; a diff can be thousands of lines but preview only ten; a completion can arrive for a shell started much earlier. Storing display strings as truth forces reconstruction, makes detailed mode unreliable and loses the source identity needed for navigation.

The model's context window is different from the user-visible transcript. Compaction can summarize the model's prompt while previous interaction history remains available to the client, subject to server retention. A million-token window is not a requirement to hold a million-token `Text` in a widget. Conversely, a 32k-context model used all day can yield far more than 32k tokens of historical conversation. Use pagination and lazy display regardless of provider context size.

Use a projection with stable block IDs derived from canonical identities. Blocks carry references to source data, presentation kind, content revision, grouping metadata and a small precomputed summary. Store long raw content once, via existing shared snapshot ownership or `Arc` references; do not clone full stdout into both a tool block and shell detail. Example conceptual types:

```rust
enum BlockKind {
    SessionHeader, User, AssistantMarkdown, Reasoning,
    ActivityGroup, Tool, SourcePreview, PatchPreview,
    PermissionRecord, QuestionRecord, ShellCompletion,
    ChildAgentLink, Compaction, GoalRecord, TurnCompletion,
    ErrorNotice, LocalCommand, HistoryBoundary,
}
struct Block {
    id: BlockId,
    source: SourceRef,
    kind: BlockKind,
    rev: ContentRevision,
    // Summary and child references, not the rendered transcript or duplicate full payload.
    summary: BlockSummary,
}
```

`SourceRef` can be a message/part pair, stable synthetic record with domain ID, or explicit local command event. Do not base identity on vector index, tool name, displayed command, hash of changing text, timestamp alone or current selection. If a synthetic group begins at the first member, preserve that group ID when later members append; if older history reveals the true earlier boundary, maintain a mapping from old group/member IDs to new group identity for anchor restoration. Block order follows authoritative chronology/order, not lexicographic UUIDs or arrival time. Keep a map from source IDs to block locations for incremental changes and search navigation. Preserve provenance of local vs server-derived records so replay doesn't duplicate them.

### 7.2 Incremental grouping and ordering

Model grouping as a deterministic projection of ordered semantic items. Define which types can join and what seals a run. Routine file reads, globs, greps, generic short shell calls and recognized routine MCP calls can be summarized into one group until a meaningful boundary. Boundaries include user prompt, assistant prose, significant mutation, approval/question, compaction, turn completion, another designated group category, and relevant status changes. Keep actual members and results. Distinct sessions, turns or ordered lanes must not merge merely because they arrived close together. Decide whether parallel calls from one turn share a group based on canonical positions. A group can be open and have multiple running members; completion of one does not necessarily seal it. A late terminal result for a sealed group still updates that group's counts.

OpenCode v2's `grouping/session.ts` and `rows.ts` are especially useful here: the former builds grouped projection entries, the latter derives render rows from messages, filters queued input and keys reconciliation so a prepend does not remount everything [O1, O2]. Borrow the separation of projection and rendering, and use deterministic IDs. Do not implement a React/Solid-style diff engine in Rust. Most changes can directly update an indexed block or the active group. Initial hydration should be one pass over the loaded page, not repeated full scans for each leaf. A pagination boundary that cuts through an exploration group requires boundary reconciliation, not two fake groups. A full rebuild may be justified on authoritative resync, revert or changing grouping policy; preserve anchor and run it outside the routine paint path.

State changes of a single tool should update only the tool, its group summary and affected overlays. Track per-member state and derive counts; use deltas only when a member actually changes. Duplicate or replayed events must not increment counters twice. A failed tool remains indicated in a collapsed group (e.g. `Ran 6 shell commands · 1 failed`); an approval-blocked member is promoted/linked to actionable prompt even if the group is collapsed. Never label all shell commands read-only, or assume successful mutation from tool name alone.

### 7.3 Compact/detailed mode and individual expansion

`Verbosity` is a rendering policy, separate from domain state. Store per-kind defaults plus per-block overrides. `Compact` shows significant prose, grouped routine work, notable changes and errors. `Detailed` expands routine calls, exact arguments, outputs, reasoning if provided and allowed, and timestamps/model metadata when available. Support individual expand/collapse (keyboard focus/Enter or mouse click) and a global detailed toggle, e.g. Ctrl+O. Keep these views backed by the same block/source model, not separate transcripts. For a large expanded output, use a nested *logical* subdocument or slices in the virtualized outer transcript, not a widget that paints thousands of rows at once. An optional focused full-output viewer offers independent scrolling.

Do not promise raw internal model reasoning if server doesn't supply it. Do not replace the transcript with an opaque generated summary on compaction. Detailed mode changes may invalidate layout heights; preserve the first visible semantic source, using member-to-group mapping when a hidden member becomes folded. Search results in folded regions temporarily expand the minimal necessary group and restore policy on leaving search unless user explicitly pinned it.

### 7.4 State transitions

Use explicit lifecycle mapping from runtime. For example, a tool can be requested, waiting approval, running, backgrounded, completed, failed, cancelled, or unknown/reconnecting; actual enumerants may differ. Distinguish shell job lifecycle from turn lifecycle. A display state can derive `Active`, `Success`, `Failure`, `AwaitingInput`, `Stopped`, `Unknown` without inventing authoritative states. If core reports only accepted/running/done, do not fabricate finer progress. Local `Cancelling…` or `Replying…` is a pending operation overlay, not a server status. Associate the operation ID with its target so a delayed response cannot mutate the wrong session.

## 8. Virtualized long-context transcript (the most important renderer)

### 8.1 Choose an anchor-first virtualizer, not a giant scrollable widget

The fullscreen transcript should be implemented as a custom viewport. It receives a visible rectangle, current anchor, block index and layout cache. It paints only visible physical rows. There is no requirement to know the exact height of every offscreen block before drawing. This makes startup, session switching, wide/narrow transitions and cold-cache scrolling tractable. OpenCode's current session route uses tail-first mounted entries and on-demand backfill, with a weighted mounting budget and semantic anchors [O3, O4]. In Ratatui we don't mount renderable trees; adapt the principle by bounding layout and painting work.

Two workable techniques exist:

- **Anchor-relative walking**: represent top position by block ID and intra-block source location. Measure visible/adjacent blocks on demand, walk forward/backward by rendered rows, start at tail when following. This is the simplest correct base for tail-first streaming and infinite/paginated history. No full-history row count required.
- **Height index**: maintain measured/estimated heights for blocks and a prefix-sum data structure, useful for random-access scrollbar and navigation. Updates for height changes and offset lookup can be logarithmic with a Fenwick tree or balanced chunk tree. It adds complexity for prepend, unknown heights and reflow. A plain Fenwick tree indexed by `Vec` position is not cheap to prepend; rebuild on page insertion off the input path or use chunked indexing with stable IDs.

Implement the first approach correctly before adding the second. Add a height index only if true global scroll thumb or random jumps require it; a block-level index and anchor navigation already support search, page scroll and message navigation without full reflow. If estimates are used, do not present a falsely exact percentage. An unknown-height transcript can have a subtle local scroll marker or no global scrollbar; user-requested absolute history navigation is still possible via semantic IDs and history pages.

### 8.2 Stable anchor structure

```rust
enum ScrollMode { FollowTail, Detached(Anchor) }
struct Anchor {
    block: BlockId,
    point: ContentPoint,
    screen_row: i32, // can be negative when the top of the block is clipped
}
enum ContentPoint {
    Text { part: PartKey, byte: usize },
    Code { source_line: u64, display_column: usize },
    Diff { hunk: HunkKey, row: u64, column: usize },
    GroupMember { member: PartKey },
    Header,
}
```

Adapt `ContentPoint` to actual document model. A source byte offset must be a valid character/grapheme boundary. Store semantic content points rather than just the row number within a wrapped block: changing width moves text to different physical rows. For ordinary scroll at a fixed width, keep a fast local cursor `(block_id, visual_row)` and map to content point before layout changes. Anchor the first visible non-padding row, record its screen y and preserve it after content changes above. If an anchor is within a collapsed group, map to group header when folded. If history is deleted/reverted, choose nearest surviving predecessor/successor using canonical order, report a meaningful boundary, never jump silently to bottom simply because an index disappeared.

### 8.3 Per-block layout and row providers

A layout cache entry must give height and a way to obtain rows by range, not always store a `Vec<Line<'static>>` for an entire giant block. Design a bounded abstraction:

```rust
struct LayoutKey {
    width: u16,
    presentation_rev: u64,
    width_policy_rev: u64,
    theme_layout_rev: u64,
}
struct BlockLayoutKey { id: BlockId, content_rev: u64, layout: LayoutKey }
trait RowProvider {
    fn height_hint(&self) -> HeightHint;
    fn rows(&self, range: std::ops::Range<u64>) -> VisibleRows<'_>;
    fn resolve(&self, point: &ContentPoint) -> Option<u64>;
    fn point_at(&self, row: u64) -> Option<ContentPoint>;
}
```

The trait is illustrative: choose an enum for most concrete block kinds rather than dynamic dispatch per cell. Small prose blocks may store wrapped rows. Large shell logs and diffs should use a range-indexed provider with line offsets, fixed-height lines for no-wrap mode, and lazy wrapping in chunks for wrapped mode. Giant single Markdown/code blocks require chunking or sub-block layout so a single visible row doesn't entail parsing/wrapping megabytes. The cache should be keyed on **effective content width** (after gutters), disclosure revision and content version. Color-only theme changes need not invalidate wrap measurements if semantic role styling is applied at paint. Changes to glyph selection, width rules or indentation do. Do not key layout by global frame counter or global session revision when one token arrives: that invalidates all historical blocks.

Store text as source ranges/owned chunks with styled runs referencing data. A `Line` is a useful transient representation for visible rows, not the universal storage format. Use `usize` or `u64` for logical rows; convert to `u16` only after clamping to the current physical `Rect`. Avoid casting an absolute total height to `u16`.

### 8.4 Tail-first rendering pseudocode

```text
render_viewport(rect, mode):
    if FollowTail:
        start at last visible block's end
        walk backwards, using cached/measured row counts, until rect.height rows fit
        do not require heights of earlier blocks
    else:
        resolve semantic anchor into current layout
        walk backwards/forwards to its intended screen row as needed
    iterate visible row slices forward until bottom of rect
    paint clipped rows and their source/hit mappings
    request bounded layout/prefetch for nearby blocks
    if approaching earliest loaded page and more history exists:
        enqueue one history-page request for this session/cursor
```

When a required block layout is missing, compute small ones immediately if budget allows; for large ones show a stable local placeholder or raw lightweight text, schedule worker and resolve the anchor again when result arrives. Prefer keeping the previous compatible frame until a new width plan is ready if doing so avoids a flash of blank content; never display stale content from a different session. When moving backward through an enormous block, use its row index/chunks rather than rewrapping all earlier lines on every key. `ScrollWheel` deltas move by visual rows, `PageUp/Down` by viewport height minus overlap, `Home`/`End` and message-jump commands have explicit semantics. At page boundary while loading, retain existing visible content, show a small loading row and do not turn repeated wheel events into repeated identical requests.

### 8.5 Cache policy

Keep three distinct kinds of data: canonical content retained by shared core, inexpensive semantic projection, and expensive width-specific prepared layout. Limit the latter by approximate allocated bytes/rows, not merely number of blocks, because a giant source file can dominate memory. Keep current viewport and a surrounding overscan (e.g. two viewport heights each direction) warm; pin active tail and current search target as needed. Use bounded LRU or generation eviction across sessions and widths. Old widths can be retained opportunistically for toggling the sidebar if budget permits; do not retain every width visited while dragging. On idle, evict cold sessions' layout caches while retaining their anchors and drafts. Avoid caching fully styled duplicate strings for both compact and detailed view for every historical item.

Large output indexing and syntax parsing should be incremental or worker-backed. Cache metadata includes memory accounting, source revision and render mode; expose diagnostic counters for cache hits, measured blocks, layout work and paint duration in a debug log rather than adding a permanent performance dashboard. Record actual bottlenecks before adding more structures. The requirement is predictable interaction on real workloads, not a synthetic FPS contest.

### 8.6 Sticky follow and unseen messages

Treat follow as an explicit mode, not a boolean set whenever content happens to scroll. On first entry to a new session default to `FollowTail`. When the user scrolls upward away from end, transition to `Detached(anchor)`. New messages, group expansion, shell completion, streaming deltas, questions and composer growth do not force follow. Returning to end via Ctrl+End, clicking the jump indicator, or scrolling all the way down re-enters follow. A user explicitly sending while reading old output can optionally jump to latest by preference; document the default and keep inspector interactions from doing it implicitly. New-message count is based on canonical new relevant entries after the last viewed end, not number of streamed tokens or redraws. If only live activity changes while detached, use `Jump to bottom` rather than inventing messages. Reset unread when presented at end, not merely when requested to jump before history arrives.

Anchor before prepending history, opening disclosure, changing width, replacing footer height, switching panes or applying late output. Restore after applying changes. If content below changes while detached, no geometry above the anchor needs modification. If content above changes height, the anchor stays at the same screen row. If the anchored block itself changes and point remains meaningful, resolve it. When at tail, recompute from new total visible end after each visible layout change, so a growing input pushes content up rather than hiding the last assistant line. Session switching restores each session's own scroll state. When a previously cached target has been evicted, load the page around the anchor (if API supports it), or retain fallback cursor and clearly indicate history loading; don't reset to tail unless anchor truly unavailable and recovery fails.

OpenCode's current `restoreScrollPosition` uses a semantic target and screen-relative y, restores after layout, and restores near a group by mounting surrounding rows [O3]. That is more transferable to Ratatui than DOM-like scrollbox offsets. Codex's native reflow and owned transcript paths likewise show why resize needs its own state [X4, X7]. Our anchor and viewport algorithm is a proposed independent implementation, not a claim that either upstream uses this exact structure.

### 8.7 Pagination, searching and hydration are separate

A session may have canonical history loaded only for its tail. The viewport cache is not the pagination cache. Use runtime pagination cursors and explicit `more`/exhausted/error state, not guessed page size or message ID ordering. One in-flight fetch per relevant cursor. Deduplicate by canonical message/part ID, merge in order and reconcile group boundary. A session switch can cancel display preparation, but fetched data may remain useful in the shared cache. Late results are committed to their original session, never the currently visible one. A gap after reconnect is a gap until resolved, not permission to show old state as complete. Handle unavailable history with explicit boundaries.

Search over canonical text/metadata (loaded history), not only rendered lines. If server-side search exists use it via shared core; otherwise state `Search loaded history` and allow incremental older-page fetch with cancellation. Search worker returns source IDs and ranges, not screen coordinates. On next/previous result, reveal needed groups, load target page and resolve to current layout. Search on keystrokes is debounced and generation-bound. Avoid scanning whole history on every keystroke in the UI thread. Copy/export similarly operates on source ranges and can load full content asynchronously if retained; a visible `+352 lines` marker is not the actual copied content unless user selects display text specifically.

### 8.8 Real regression cases

- A 500k-token session with an enormous write preview and multiple concurrent background shells; while wheel scrolling older prose, a stream arrives at the tail. The old prose must not move or cause a full parse.
- Resize from wide split to narrow and back while halfway through a wrapped paragraph, with a multiline draft. The same source words remain near the same viewport row; draft cursor remains correct.
- Load earlier history where the first current group actually began earlier. No duplicate group, no missed failed member, no lost anchor.
- Open detailed mode on a giant log, scroll past 65,535 logical rows, close and reopen, search a line near the end. No integer truncation or whole-log repaint.
- Switch away during a short final assistant text and return after completion. It appears once and in correct order; no active-cell overwrite.
- Reconnect while detached with missing history; show uncertainty and repair without replacing draft or moving to end unexpectedly.

## 9. Text engine, theme and normal transcript cells

### 9.1 Text is not a sequence of byte-width characters

All display primitives need one shared cell-width implementation. Use `unicode-segmentation` for grapheme clusters and a compatible `unicode-width` policy for terminal cell widths. Preserve source byte ranges separately from grapheme and visual coordinates. Combining marks, CJK wide characters, emoji sequences, variation selectors and ambiguous-width characters can differ across terminals. No library can guarantee agreement with every font/terminal; choose consistent policy, offer a conservative ASCII fallback for decorative glyphs and test actual supported hosts. Never clip a wide glyph halfway or split a grapheme to satisfy a column limit. When width is insufficient to fit a wide glyph, substitute a safe placeholder with source mapping rather than loop indefinitely. Expand tabs relative to content/gutter policy; sanitize control characters before drawing. Preserve intentional newlines, trailing spaces in code where relevant and indentation in Markdown.

Implement a `StyledRun` with source interval, semantic role, link/attachment identity if present, and grapheme widths as needed. Wrap by display cells, not bytes or Unicode scalar count. A row builder receives prefix, continuation prefix, optional gutter, available cells, wrap policy and source runs. Prose uses word wrapping with grapheme fallback for long unbroken strings. Code defaults to horizontal clipping/scrolling in detail views; inline previews may wrap or truncate based on explicit setting. Indentation is applied once; continuation lines keep the same hanging indent. Measure and paint use the same algorithm. Avoid using Ratatui's paragraph wrap for measurement but an unrelated textwrap crate for paint.

A concrete row record can contain source interval(s), cell count, semantic spans, virtual padding, and optional clickable target. Keep hit-testing intervals in display cells. This supports finding the exact word under a mouse drag, selecting a code row, opening a path and resolving anchors. Implement clipping at the row-provider boundary and paint only the visible slice. `Buffer` accepts cells/spans; ensure a previous wide glyph doesn't leave a trailing stale cell. Test against `TestBackend`, including backgrounds of trailing spaces and right-edge glyphs.

### 9.2 Markdown

Use a real parser (`pulldown-cmark` or another reviewed Rust Markdown parser) for canonical completed Markdown, not regex over arbitrary model text. Build a block AST or flattened semantic block stream for paragraph, heading, list item, nested lists, quote, fenced code, inline code, emphasis, link, thematic break, table and plain fallback. Do not render headings as giant banners, add boxes around every code block or reserve many blank lines. Terminal styles are sufficient. A list uses a narrow marker and hanging indent. A table may need horizontal scroll or a stacked fallback at narrow width; never let it force the entire transcript wider. Fence language tag is muted if displayed. Links are text in inherited theme accent, with a safe open action; never execute a link as a command. OSC 8 terminal hyperlinks are optional and capability-gated; application click handling can work without them. Do not auto-open network links or terminal escape sequences in model output.

Streaming is harder than completed Markdown. Maintain source chunks and a small mutable parse frontier. Completed paragraphs and closed fences can often be committed; constructs such as references, tables, list continuation and setext headings can change earlier interpretation. Use conservative stable boundaries or fallback plain text for the incomplete tail, then reconcile the final parsed message. Do not promise arbitrary Markdown incrementality from pulldown-cmark. For a very large completed message, split AST layout into blocks; parse in a worker with limits. No rescan of entire prior conversation. A single short message followed by a tool should be committed even if it has no trailing newline. Preserve exact raw text for copy/export. Test incomplete fences, Unicode across chunks, nested lists, streaming inline code, final correction and cancelled generation.

### 9.3 Syntax highlighting

Use a reviewed highlighter (e.g. `syntect` for broad language support, or tree-sitter plus explicit highlight queries for chosen languages). Do not assume a tree-sitter parser ships with correct highlight queries for all languages. Cache token ranges separately from width layout and theme colors. For a preview of the first ten lines of a file, parse enough context for correct lexical state; for an arbitrary hunk in a multiline string, standalone highlighting may be approximate unless original source is available. Label fallback to plain syntax when parsing fails. Do not block on loading entire remote source files simply to color a few lines. Background parse tasks use content identity and revision; if source changes, results for the old version may still belong to an old historical diff, never the new one. Large files are previewed with a byte/line budget; full inspection can progressively load more. Use shared libraries already in the workspace where appropriate, without importing GPUI into a TUI.

### 9.4 Semantic palette

Use `Theme` roles rather than arbitrary RGB values embedded in cells. Roles: foreground, muted, subtle separator, selection background/foreground, user band, assistant marker, active, success, error, warning, link/path, code token kinds, add/remove backgrounds and gutters, context line, disabled, placeholder, focus. Base terminal background is reset/inherited; user bands and diff rows are the intentional exceptions. Provide light/dark defaults, ANSI 16-color fallback and truecolor where available. Color conveys secondary meaning only; `+`, `-`, `failed`, `waiting`, `stopped`, counts and focus markers remain readable without color. Keep contrast in both themes, especially dimmed removed code, inactive titles and selected rows. Avoid styling whole tool cards with saturated colors. The main transcript uses a small left gutter and one blank separator between semantic blocks where needed. No decorative borders around ordinary prose. Do not render faux window controls or terminal host tab strip.

### 9.5 Cell recipes

| Cell | Build method | Important details |
|---|---|---|
| Historical welcome/header | One semantic block of 2–4 rows, narrow fallback | Version and current session identity, model/effort, path; optional cat at wide width, no persistent banner. Use session-start metadata or explicitly label current defaults; don't rewrite history after model changes. |
| User message | Fill transcript-width band with selection-like background and render prefix plus wrapped source | First row marker, continuation aligned; attachment list below, source mapping. Empty user messages only if canonically valid. No background spill into diff panel. |
| Assistant prose | Marker plus Markdown row provider | Marker only on first paragraph/block of the relevant message segment; subsequent paragraphs/list indentation, no repeated avatar. |
| Routine group | Single muted row, emphasized numbers | Group label generated by type counts, stable ordering and pluralization; active/failed/blocked suffix, expand target. |
| Notable tool | One glyph, concise title, subordinate connector row | Use typed arguments, success/failure and output summary. Keep long paths clipped or wrapped with detail available. |
| Reasoning | Collapsed indicator or detailed text if available | No manufactured thinking; if unavailable show no raw reasoning. |
| Write | Tool heading + summary + preview rows | Source line numbers, highlighted code, exact omitted-line count only when known. |
| Patch | Tool heading + additions/removals + hunk rows | Unified gutters, full-row semantic backgrounds, omission marker. |
| Error | Localized warning/failure line | Scope and actionable detail, distinguish error from interrupt/reconnect; no duplicated giant error box. |
| Command/compaction | User-style command record when actual submission and subordinate result | Local commands that only open a view need not create fake server message. Compaction is authoritative event with expandable summary. |
| Completion | Muted historical star/ASCII marker + duration and clock time | Freeze on terminal event; include surviving shell count as snapshot at that moment if known, not live rewritten history. |
| Background completion | One explicit terminal lifecycle record | Correlate job ID, description, exit status; replay idempotently; attach output link. |

Use deterministic whitespace rules: blank space between major entries, not both trailing and leading blank rows from every child; no blank between heading and its subordinate result; group entries compact; user band visually distinct without padding on both sides. The first reference's §§4–7 have detailed presentation examples. Implement cell recipes as independent pure modules/functions with shared row builder, not 2,000-line match arm in the app controller. Tests should assert actual row strings, styles, source ranges and clipping.

## 10. Tools: classification, projection, lifecycle and inspection

### 10.1 Normalization

Create typed `ToolPresentation` from canonical tool parts. Prefer structured tool kind/arguments/metadata from shared core. If a known tool is represented by a string name plus JSON, interpret only verified fields, handle unknown or malformed input gracefully and preserve a generic fallback. Recognized display categories: read/search/list, shell, write/edit/patch, MCP/custom, task/subagent, task stop/background control, user question/permission, other. Classify based on actual server tool semantics and result, not a hardcoded list of Claude tool names. For example an OpenCode v2 shell tool may mutate source; do not imply it is read-only simply because it collapses into `Ran N shell commands`. A tool can be unrecognized and still provide valid output. Do not use a generic JSON dump as default compact presentation.

Build typed summaries and structured details as separate layers: `ToolHeader { label, subject, state, description }`, `ToolDetail { arguments, result, diagnostics, output_ref, change_refs, permission_ref }`. Each may be partially available. `ToolStatus` from core maps to presentation. An MCP call's compact label is server/tool identity and count if grouped; in detail show tool name, safe parameters, returned text/resource metadata, failures and duration if available. Do not expose secrets in raw args or settings; apply consistent redaction before display/export where required, with a clear omission marker. Never execute terminal control sequences returned by tools. Long JSON should render via bounded pretty-printing or viewer, not synchronously expand into every visible frame.

### 10.2 Running tool appearance and group transitions

When a tool begins, insert/update at its canonical position. A running spinner occupies the exact marker gutter used by completed dot. If arguments stream incrementally, display only stable fields (e.g. `Writing…` until path known), then update header in place. Do not add new transcript rows per progress tick. A group of routine calls starts as a summary such as `Reading 2 files…` and settles to `Read 2 files`; mixed calls use stable phrase order. Completion is derived from member states. If one fails, keep failure count visible and show a short useful detail if warranted; a pending permission must be accessible immediately. If a tool result arrives after prose, update its original entry instead of moving it below later prose. Distinguish chronology of invocation vs a separate significant notification such as a background completion event; only add the latter once when supported by canonical/event model.

Animations must not affect block identity or cache height. A change from `Reading…` to `Read` might change wrapping at a narrow width; use stable prefix region, truncate optional subject, and invalidate only that block's layout on meaningful text change. A live tool can change from ordinary inline summary to a detailed notable change once result establishes it; preserve source ID, remeasure, and restore detached anchor. No artificial minimum delay that holds actual result back to show an animation. Quick tools may complete before one frame; show the completed result, not a fake flash of active state.

### 10.3 Tool detail view and disclosure

Define `InspectTarget::{Tool(ToolId), Output(OutputRef), Source(SourceRef), Diff(ChangeRef), Shell(JobId), Child(SessionKey)}`. The transcript renderer emits target hit areas, and keyboard message/block navigation reaches the same actions. Enter on a collapsed group toggles expansion; a secondary `inspect` binding opens focused detail of selected tool. In detailed mode a tool can show all result parts but keep very large output bounded by a folded preview. `Open full output` opens a dedicated bottom/full view. Display provenance: command, cwd/server, started/completed time if known, exit/error status, result, truncation and availability. The view reads live source data, not a copied snapshot that goes stale while running. Closing returns the transcript scroll/focus and draft exactly; it does not stop the job or send a message. Maintain source target even if underlying group collapses while viewer is open.

OpenCode v2's `message-parts.tsx` (`toolDisplay`, `InlineToolRow`, typed part components) and Codex's `exec_cell` separation are suitable references [O5, X8]. Borrow typed adapters and separation of model from presentation, not their exact code or tool catalog.

## 11. Inline changes, syntax previews and the diff model

### 11.1 Establish what a diff means before rendering it

The first document distinguishes direct write/edit tool previews, shell-observed changes, turn/session changes and repository working-tree status. These are distinct scopes and must not be silently combined. A direct tool edit can report a known patch. A shell-observed change can indicate files changed during that command, including another process's edits, not attribution. A session net diff depends on an actual baseline and subsequent changes; if core/server cannot prove ownership or baseline, display working-tree diff as such. Avoid claiming `+64` is a session-total merely because a historical tool added 64 lines; later edits may reverse it. No snapshot collected from local Git for remote project without explicit remote execution capability. Never send model-generated paths into shell interpolation. Use structured arguments or shared filesystem API, and retain server path identity (including Windows case/normalization and remote path semantics).

Use one typed patch model for inline and pane rendering. Example:

```rust
struct DiffDocument {
    scope: DiffScope,
    baseline: Option<BaselineId>,
    revision: Revision,
    files: Vec<FileChange>,
    completeness: Completeness,
}
struct FileChange {
    id: FileChangeKey,
    old_path: Option<RemotePath>,
    new_path: Option<RemotePath>,
    status: ChangeStatus,
    hunks: HunkSource,
    additions: Option<u64>,
    deletions: Option<u64>,
}
enum DiffLineKind { Context, Add, Remove, Header, NoNewline, Other }
```

A parsed hunk tracks old/new start and lengths, old/new line numbers per row, kind, text range and stable hunk identity for a specific revision. Context increments both counters; deletion old only; addition new only. Handle zero-length ranges, added/deleted files, renames, copies, mode-only changes, binary files, untracked files, missing newline markers, path quoting, CRLF and partial patches. If a patch is malformed, show raw bounded patch with parse error rather than guessed line numbers. Store counts as optional when incomplete. If generating a diff from full known before/after text, use a reviewed diff library (e.g. `similar`) or shared diff service, run large work off UI thread, cap memory and label scope. Do not reconstruct historical before/after from current disk when file has since changed. Source of truth belongs in shared core if both Sandcat and marg-rs need it.

### 11.2 Write preview

Header `Write(path)` or OpenCode-specific equivalent, muted/colored marker, subordinate `Wrote N lines to path` if confirmed, then typically ten numbered source lines. Use an explicit preview policy e.g. 10 physical source lines and max 20 wrapped visual rows, max byte budget, with exact omitted count if known. Distinguish physical source lines from wrapped display rows; if long line clipped say `line clipped` or provide full detail. Source line numbers right-aligned, narrow gutter, code syntax roles. On expand, navigate to shared source/patch viewer with correct historical content. For a 400-line write, never load/render all 400 lines just to display `+390 lines`; summary metadata and requested first slice suffice. Empty file write and delete are meaningful, not error if server says successful.

### 11.3 Unified inline diff

Use unified view as default because terminal width is constrained and it preserves chronological flow. Header and subordinate addition/deletion count followed by selected hunks. Each physical line paints number gutter(s), sign, and syntax-colored text; entire content row including remaining spaces has add/remove background. Context rows inherit background. Use old number on removed rows, new number on added rows, both if there is room and useful; preserve consistent right alignment. Continuation of a wrapped line should not increment source line number; show sign on first visual row or subtle continuation marker, preserve background. For code detail, default no wrap and independent horizontal scroll; in compact inline previews clip with a visible marker and offer expansion. For narrow widths remove secondary gutter first, never sign. Hunk separators show omitted context and separate disjoint regions without repeated giant header. Render `…` with count when calculable. Do not apply background across adjacent pane or full terminal width beyond the conversation area.

For inline patches choose bounded previews with context around changed lines, not the first N rows blindly if the first many rows are context. Respect changed-hunk order, show at least representative changed rows and explicit omitted counts. Huge hunk gets first/last or first changed portion with `… +N lines` and `/diff` access. Diff preview is not a review or proof tests passed. For partial shell-generated changes provide a subordinate provenance annotation. If parsing/highlighting asynchronous, use raw plain patch preview immediately with same row geometry where possible; upgrade style once ready.

Codex's `diff_render.rs` is a direct Ratatui-oriented reference for patch-specific rendering rather than generic tool text [X9]. Preserve that modularity; do not copy its full patch renderer or assume its styling is our target.

## 12. The diff window (wide default, narrow fallback)

### 12.1 Data and screen state

The diff panel is an independently scrollable view over `DiffDocument`, not a second transcript. Maintain per-session `DiffUiState { visibility_preference, preferred_width, scope, selected_file_id, selected_hunk, anchor, horizontal_offset, follow_changes, focus_subregion }`. A change to the working tree updates document revision and reconciles selection; it does not necessarily jump to the most recently changed file. Default choose first meaningful changed file on initial open or latest file when no selection, then keep selection while user inspects. If a selected file disappears, select adjacent surviving file and show scope/revision change where relevant. Preserve old/new path labels for rename. Never reset transcript scroll when changing diff selection. Multiple sessions can have different diff widths/preferences, or a global width preference plus per-session selection; document which is stored. Initial recommendation global default width and per-session override/selection.

### 12.2 Panel structure

A single subdued vertical separator; no double boxed pane. Top row `Changes` with scope and count, perhaps `session`/`working tree`, a compact list of changed paths with add/remove counts, and a selected-file hunk viewport. At moderate height allocate e.g. up to five rows to file list and rest to hunk viewport; at low height render one selected file line plus file-picker action. Make file list independently scrollable when focused. Large lists use virtual rows and stable IDs; do not render every path. Pane footer has focused commands (`Tab focus`, next/prev file, next/prev hunk, `/diff` expand, close). It should not show the conversation's permission/agent counters redundantly. On no changes display a single subdued `No changes in <scope>` or loading/error state, not a huge empty dashboard or invented zero before data loads. Auto panel remains available if wide by preference; allow user hide to get full text width. A file whose diff is not loaded shows a file header and local loading/error with retry; list remains usable.

### 12.3 Interaction

- `Tab`/explicit pane binding moves focus between composer, transcript and diff subregion according to configurable keymap. Avoid consuming Tab during slash/mention completion; provide explicit focus shortcut. Click activates pane and selects file/hunk. Scroll over pane affects it only. Divider drag updates preferred width; keyboard equivalent adjusts by a few cells. `Esc` in diff view exits focus or closes full-screen diff before global interrupt.
- `j/k` or arrow keys scroll selected focused region, next/previous file and hunk via documented actions; horizontal scroll for no-wrap rows. `Enter` on a file focuses its diff or opens full viewer. `Home/End` local to pane. Provide unified diff search by file name/text with source anchor. A small scope selector offers only supported scopes and labels unknown baseline. Optional side-by-side view only when width supports two meaningful gutters and bodies; default unified, never squeeze both columns into unreadable width. An expanded diff can use the entire terminal, but retain return focus/scroll/draft.
- `/diff` opens/toggles the pane if fits, otherwise full diff view. A tool's inline patch action may open historical tool-specific diff, not overwrite selected session net diff; keep `return_scope`/view stack or dedicated inspector. Explicitly distinguish review vs diff inspection. Opening is read-only. If later adding apply/revert operations, require authoritative shared API and deliberate action with conflict/baseline check; not part of rendering implementation.

### 12.4 Incremental updates and remote changes

Subscribe to shared revision/events that actually prove diff change; debounce burst refreshes (e.g. after multiple edits) with a single in-flight request per scope. Do not run `git diff` every frame or on spinner tick. If server publishes complete patch, use it. If only file-change hints, fetch via shared service, label stale snapshot until refreshed. Do not silently replace a selected historical patch with current working tree. On completion of a tool, update inline preview from that tool result and panel separately according to its scope. Cancel display work on close where appropriate but don't cancel domain mutation. Cache parsed hunks/highlight across pane and inline where source revision agrees, layout per width. Huge diff body uses same row-provider machinery with hunk prefix index, not entire `Paragraph`. Changing file uses stable anchor for return; late asynchronous result checks selected doc revision/key before appearing. If offline, retain last known document with timestamp/stale label.

### 12.5 Acceptance

Open 150-column terminal: diff panel automatically present, composer still fully usable in conversation column. Resize to 80: panel folds, `/diff` opens full view, return to same draft and transcript anchor. Resize back: previous panel file/position restored, explicit closed preference respected. While user reads old diff, agent edits another file, current selected file remains unless deleted; update counts and stale/refresh status accurately. A 10,000-line patch doesn't block wheel scroll or typing. Remote Windows and Linux paths stay distinct and accurately displayed. Binary/rename/mode-only/no-newline cases render without invented source lines. A side pane scrollbar/scroll gesture never changes transcript anchor.

## 13. Shells: short foreground, live foreground, background, output inspector

### 13.1 Do not implement a second process manager

Shell execution belongs to OpenCode/server and the shared runtime. A shell tool call is not automatically an interactive PTY. A user-initiated command may be routed through a server shell API, distinct from a tool invocation; an actual terminal session is a separate capability. For marg-rs, first implement the observed shell job UX (command, status, output, background/stop and inspect). Do not implement a local `std::process::Command` in the TUI to emulate missing remote shell control. Do not build a full VT terminal emulator simply to show `cargo test` stdout. If later embedding interactive PTY, use a separate terminal session feature/shared terminal library with input, resize and escape parsing, not the transcript log widget.

Map authoritative `ToolId` to `JobId` only when the runtime provides correlation. Store origin session, description, command as reported, working directory/host if known, started/finished timestamps, status, exit code/signal if known, background flag, output source/retention and allowed actions. Some OpenCode versions may expose background operation at session scope (OpenCode v2's prompt source calls `session.background({ sessionID })` for blocking tools [O6]), not per job. Expose exactly the available granularity. If backend can background all blocking tools rather than a selected one, label action accordingly; don't pretend one job was detached. If stop is unsupported, hide/disable with explanation, not send an unrelated interrupt. Runtime capability discovery must distinguish supported, unavailable, unknown/reconnecting.

### 13.2 Foreground ordinary shell calls

When tool begins, active group/header shows concise description or command, running glyph and elapsed if long enough to matter. Quick completion may be seen only as `Ran 1 shell command` or a mixed group. Use tool summary as ordinary case, but promote explicit user commands, important failures, notable side effects and substantial relevant result. Output retained separately. A compact group can still show `1 failed` with selectable failed member; do not hide failure behind an unconditional collapse. If a command emits progress, keep a bounded last useful line or small tail in active tool detail, not every log line in parent transcript. Exact exit code may be unknown; label accordingly. On completion, update same tool entry and seal group at correct boundary. If a direct foreground command blocks interaction by server design, composer still allows editing and supported queue/steer or cancel; never block UI waiting for shell.

### 13.3 Background operation

A `BackgroundBlockingTools`/`BackgroundJob` action is dispatched from keymap (`Ctrl+B` proposed) only if supported and active. On press set local pending request indicator, keep existing running state until accepted/confirmed. Duplicate presses while pending are ignored or explain pending. When backgrounded, show quiet `1 shell` footer derived from unique live background jobs, optional count in manager and one historical status annotation if canonical. The underlying turn can continue or end depending on runtime; do not infer completion. A job can outlive a turn and potentially TUI attachment. Whether it survives client exit depends on server ownership, not UI route. The status count remains accurate while inspecting another shell/subagent. If capability only reports aggregate state, show aggregate count and limited actions, not fabricated job details.

### 13.4 Streaming output storage

Use a separate `OutputStore` abstraction consuming core-provided output snapshots/streams/pages. Retain raw data through shared storage when available, with bounded in-memory hot tail, line offset index and explicit truncation/omission metadata. Don't keep both entire original log and copies per renderer. Decode bytes incrementally (UTF-8 partial chunks if byte stream), preserve incomplete final line; normalize CRLF without stripping literal meaningful characters. Treat carriage-return progress updates as replacement of current logical line in rendered log, with policy for raw export; backspace/tab behavior explicit. Parse permitted ANSI SGR styles using a reviewed parser, sanitize OSC/DCS and other terminal control sequences; never forward untrusted raw sequences to stdout. If only strings arrive, respect runtime encoding and revision semantics (append vs replace). ANSI cursor positioning/full-screen TUIs are not faithfully representable as line logs; label output as log and avoid pretending to emulate a PTY. For huge output index lines in chunks and provide paged reads for older logs. Retention policy may be server-limited; say `earlier output not retained` rather than blank.

Output scroll state has `FollowTail`/detached anchor like transcript, independent. Live append updates last partial line, preserves detached scroll, displays unseen-output hint. Wrap toggle/horizontal scroll preserves source point. Search over loaded/available output with clearly labeled scope. No output yet is distinct from loading, suppressed/redirection, unavailable and failed fetch. If command redirects output to a log file, inspector shouldn't invent contents from empty stdout; show actual command and `No output received`, and an explicit fetch/view file action if supported.

### 13.5 Task manager and shell detail

Down-arrow hint when tasks exist opens `TaskManager` bottom sheet or full view if space insufficient. Rows grouped by running, awaiting input, completed/failed/stopped, with kind label, description, elapsed/age and selected marker. Keep completed entries accessible with reasonable paging, not unbounded permanent list. Distinguish root-session list from tasks. Manager selects by stable task key. Enter opens shell detail/child session; `x` stop with appropriate confirmation policy, disabled if unsupported; Esc/back returns. A task disappearing due to retention or cancellation must show resolved/unavailable state and not accidentally select/stop the next row. Activity in other sessions may show aggregate overview but manager is session-scoped by default; label any cross-session view.

Shell detail renders as bottom sheet matching screenshot S05: header description, `shell` kind label, status, runtime, command wrapping/clipping, output header and viewport, bottom hints (`← back · x stop · Esc close`). At sufficient height keep some transcript above and let output use remaining allocated rows. At small height promote detail to full body (retain top header and footer) rather than show two unusable lines. Long command itself has a bounded preview with expand/copy. Output viewport is virtualized, independent focus and wheel routing. Closing leaves process and normal prompt intact. On completion while inspector open keep detail visible, status becomes exit code/failed/stopped, timer freezes; no automatic dismissal. Stop sets pending state `Stopping…`; wait for authoritative event, report rejection and keep view. Distinguish stopped by user, interrupted by parent, nonzero exit and lost connection. Do not mark as success just because stop request succeeded.

### 13.6 Completion and notification rules

When a background job ends, update manager, footer count and original tool state, and show one chronological completion line if server event or durable local event policy supports it. Use stable job completion key across replay and reconnect; do not duplicate on every snapshot or restart. If original transcript already contains canonical completion notification, project it rather than generate another. If disconnected and outcome unknown, retain unknown state; don't keep elapsed timer as if actively running forever, label last known status and elapsed if available. If runtime later confirms, reconcile. User can open completion line to output viewer. A completed turn footer may show `1 shell still running` as historical fact at turn end, while current status row may later show zero; no contradiction. A new assistant turn triggered by background completion is a server behavior, not something the TUI starts automatically.

## 14. Subagents and child transcripts

### 14.1 Three distinct entities

Root sessions (shown in projects overview), child subagent sessions (linked to parent tool/session), and task/shell jobs are different. Model each from canonical relations. Do not infer a child from a session name or agent type, or list all root sessions in subagent manager. A child can have nested children and background jobs of its own; navigation should use composite session keys, parent link and optional invocation ID. If server returns only a tool result and no child session ID/transcript, show result and indicate live inspection unavailable. Do not fabricate child messages or duplicate parent reasoning. Agent definitions (model/role) are not agent instances; a model picker is not a session switcher.

### 14.2 Parent transcript presentation

A child invocation has compact notable row or grouped agent activity, title/role and task description, running marker and optionally bounded current activity summary. The parent doesn't inline every child read/search by default. On completion show result/summary and link to child transcript when available. If a subagent asks a question or approval and runtime can route it to user, surface a needs-input marker at parent link and overview counts; actual reply targets child/request ID. Never treat parent permission as automatically applying to child. Maintain order/identity even if child finishes while parent has moved to later prose. Child error and cancellation are explicit. A parent turn ending does not automatically mean every child is done; derive independent status.

### 14.3 Child viewer

Reuse the exact `TranscriptViewport`, projection, text engine and disclosure behavior for child transcript. Do not create an impoverished second log widget. Route to a child detail or full session-style view with breadcrumb `parent › child title`, explicit back/return and child-specific task/permission state. At sufficient space task sheet can show summary/latest few child entries; for real reading open full view so transcript has useful height. Keep per-child anchor, disclosure and draft if child supports sending; if read-only, replace composer with status and return hint (no fake editable prompt). If steering/responding is supported for that child, use same composer and shared admission path scoped to child. Separate child view focus from parent. Parent continues to update behind it; on return restore parent anchor/draft/diff selection, do not blindly follow newest activity unless parent was following. Child nested path is a stack of session keys and view-return records; detect missing/cyclic parent relationship as data error, don't recurse indefinitely.

### 14.4 Manager and root overview distinctions

`← N agents` footer denotes other root sessions or an overview link (choose exact label so it isn't confused with subagents), while `N subagents · N shells · ↓ manage` denotes selected session's child/task activity. First document corrects the earlier conflation. Marg-rs can label `← projects` and separate root count, even if adopting Claude-like arrows. Root overview opens independent sessions, child manager opens children/tasks. If active child needs input, show compact `1 subagent needs input` and allow direct navigation. A user should not have to guess whether arrow means a child or a remote project. Counts are scoped and not duplicated per message. Cancel/stop only targeted job/child if shared capability supports it; root interruption, child interruption, detach and stop are distinct actions.

## 15. The left-arrow / projects overview

### 15.1 Data model and route

This is a first-class route in `App`, not a modal covering a cloned session view, and not a list of raw working directories. Its data comes from shared coordinator's project/session overview across configured servers. The user's existing Margarita conventions include Local/Remote/Active/Needs input filters and machine grouping; preserve useful behavior rather than copy Claude's single-machine overview literally. Key project by server + canonical project/workspace identity, root session by server/session key. Use returned project label and path; do not combine identical paths on different machines. Include connection status and stale data if remote unavailable. If core can enumerate only some projects/sessions, label scope and loading; never claim all sessions. Child sessions are reachable from parent/task manager, not top-level by default (optional filter for exact child ID/search if supported).

`OverviewState` retains selected key, filter, query, collapsed project groups, viewport anchor, new-session draft, selected destination server/project and defaults. On `OpenOverview` save current session's focus/anchor and switch route without interrupting, unsubscribing canonical session or flushing draft. On return Esc restore prior route state. A root-session attach is navigation, not start/stop. Opening a busy session requires loading its available history tail and pending input without waiting for full history. If runtime needs explicit attachment/lease, use shared API and show pending state; never spawn duplicate server connection. A failed attach leaves overview with error and selection intact. New-session composer creates only on intentional submission and successful core admission, not selecting a project.

### 15.2 Layout and responsive table

Header: compact cat/brand/version at wide width, new-session model/effort/agent defaults and destination project/server, summary counts. Narrow omit mascot, wrap metadata or truncate path with inspect action. No permanent per-row boxed cards. Tabs/filters on one line when fit; keyboard switch with contextual binding and overflow choice when narrow. Rows grouped by needs input, active, completed/idle/error or by machine/project with status subgroups; choose a deterministic hierarchy. Recommendation: filter tabs first, then machine/project groups within filtered results, with `Needs input`/`Active` priority for All and explicit stable group headers. Existing Margarita machine colors may use subtle marker accents; never rely on color alone. A selected row has subtle full-width background and chevron, preserving status glyph visibility. Fields wide: status marker, title, project/server distinction, latest summary, relative time. Use measured column widths, not fixed percent that makes title unreadable. Narrow drop summary first, then age or project column if group header already supplies it, then compact status; title must retain usable width. Long summaries truncate by grapheme/cell with ellipsis. Never wrap every session into multi-row cards unless explicitly chosen accessibility mode. Group headings and empty state take minimal rows.

Implement as flattened `OverviewRow` vector of small metadata references with stable row identity, filtered/grouped/sorted once per relevant change, and viewport over fixed-height rows. `List`/`Table` can render visible slices, but custom row painter is easier for optional columns, section headers and selection. Maintain row index map for selection. Sorting by recent activity is sensible, but never reorder on relative-time tick alone; use actual activity timestamp. During updates retain selected key even if row moves between groups, scroll it into view only if selected/focused, otherwise preserve current top key. If selected item disappears choose nearest eligible neighbor and label disconnect/removal. Lazy pagination per server, cursor and filter where supported, don't enumerate all historical sessions synchronously every switch. Search exact session ID, title, project and server metadata; if server supports older history search use shared core; clearly distinguish loaded-only. Avoid search that silently omits old-created-but-recently-active sessions because pagination sort differs from display sort.

### 15.3 Navigation, focus and new-session composer

Left-arrow in empty composer can open overview only when context explicitly advertises it and no selection/cursor motion is needed; never steal ordinary left arrow in nonempty draft or at start of text. Prefer configurable explicit action as well (e.g. Alt+Left or command `/projects`), and click on hint. In overview arrow keys navigate rows if list focused, `Enter` opens selected session, `Space` quick reply only if supported and clearly focused, `Ctrl+X` remove/archive with deliberate confirmation and accurate semantics (detach vs delete vs stop). `Esc` returns to originating session; Ctrl+C local cancel first then deliberate quit. New-session composer is separate field with same editor/attachments but different target; `Tab` or explicit focus action switches list/composer. When composer has text, Enter submits new session, never opens selected row; when list focused, Enter opens row and doesn't submit draft. Preserve new-session draft and destination when inspecting old session. `Ctrl+N` or `/new` opens/chooses new target. On remote destination change, refresh capabilities/default models; don't carry unavailable model silently. Allow selecting project/server via picker, not typing hidden paths into command shell. Show current defaults and target above input so accidental creation on wrong machine is unlikely.

If overview needs reply to pending question, open correct session/request or scoped quick-reply view; do not send free text as answer to a typed permission request. Background notifications on inactive sessions update needs-input/completed status and optionally terminal title (`2 awaiting input`) with sanitized text. No intrusive modal stealing active session's draft for a different remote unless explicitly configured. On terminal resize apply same layout solver. At narrow width ensure `Needs input` entries visible before completed rows. Footer remains fixed; no blank completed region swallowing list height due to fixed allocations. Test many sessions and projects with identical titles, active sessions across remotes, remote reconnect, status changes while list selection and new-session composer are both present.

Codex's current `app.rs` declares dedicated agent-overview, navigation, thread-routing and picker modules [X10]. This is a useful separation; do not model its account/worktree behavior as OpenCode capabilities. OpenCode v2 also uses session navigation and anchor persistence [O3]. The proposed machine/project view is marg-rs-specific, based on existing Margarita requirements rather than literal Claude implementation.

## 16. The bottom pane: one persistent editor, several temporary surfaces

The footer is the part most likely to become janky if implemented as a set of independent components that each decide their own size, input ownership and visibility. The solution is a single bottom-pane controller with a permanent composer model, a typed stack of temporary views, a layout policy and a priority-ordered hint system. Codex's current `bottom_pane/mod.rs` explicitly retains the composer while other views replace it, routes input to the top view and resets pending key chords at transitions [X11]. That design fits our requirements exceptionally well. Adopt the principle without copying the implementation.

### 16.1 Data structures and render contract

```rust
struct BottomState {
    composer: ComposerState,
    views: Vec<BottomView>,
    pending_requests: RequestPresentationQueue,
    hint_state: HintState,
    return_focus: FocusOwner,
}
enum BottomView {
    CommandPalette(CommandPaletteState),
    Picker(PickerState),
    Permission(PermissionViewState),
    Question(QuestionViewState),
    TaskManager(TaskManagerState),
    Shell(ShellViewState),
    ChildSummary(ChildViewState),
    Diff(DiffViewerState),
    ToolDetail(ToolDetailState),
    Usage(UsageViewState),
    Settings(SettingsViewState),
    Help(HelpViewState),
    Confirm(ConfirmationState),
}
enum Placement { InlineAboveComposer, ReplaceComposer, FullBody, Centered }
```

Keep editor state independent of whichever view is currently visible. `BottomView` variants hold only local interaction state and target IDs; domain data lives in shared state. Large output/diffs are references to shared data plus viewport state. A bottom view's interface should be small: `measure(available, data) -> LayoutRequest`, `prepare(rect, data) -> ViewPlan`, `handle(action, data) -> Outcome`, `hints(data) -> HintSet`. A tagged enum and focused functions are enough; a trait is useful only if it reduces dispatch duplication. Do not invent a generic HTML component runtime. Views are not separate OS windows. A centered dialog is painted last over current view with `Clear` on its rectangle and a focus owner that prevents click-through. Bottom sheets replace composer region rather than stack large blocks of text atop it indefinitely.

### 16.2 Exact placement policies

| Surface | Normal placement | Narrow/short fallback | Input ownership and return |
|---|---|---|---|
| Ordinary input | Rule-bounded composer with optional status strip | One visible line, internal editor scroll | Composer owns editing; transcript and diff selectable separately |
| Slash completion | Small list above composer, same conversation width | Fewer matches, one selected row and scroll | Editor retains text; completion intercepts Up/Down/Tab/Enter only when active |
| Path/agent completion | Same as slash menu, anchored to current token | Compact menu, explicit loading | Escape cancels menu, not turn |
| Queue preview | Bounded rows above composer; collapsed if many | One count plus expand | Queue selection independent, no implicit submission |
| Agent question | Replace composer with prompt/options | Full-body request form | Draft retained; targeted question reply; Esc only closes when policy allows |
| Permission request | Replace composer or centered focused sheet | Full body | Scope/target and exact action visible; no ordinary send |
| Task list | Bottom sheet | Full body | Manager owns arrows; Escape returns to composer |
| Shell output | Replace composer with details and log | Full body with log viewport | Output scroll; stop action; close without stopping |
| Child agent | Summary sheet, full transcript on open | Full child route | Child focus and target; parent restored on return |
| Diff | Right pane if fits; full viewer or temporary sheet for tool patch | Full-body diff | Diff focus; Escape/back closes; draft unchanged |
| Model/agent/effort picker | Compact bottom list or centered dialog | Full list view | Selection/confirm, old values on cancellation |
| Status/config | Tabbed modal/full-body view | Vertical tabs/list | Settings navigation, apply/discard; no accidental chat send |
| Full transcript search | One-row search bar above viewport or bottom sheet | Single field with count | Navigation action reveals source, not model prompt |
| Confirmation | Centered overlay over current view | Full focused message | Only confirmation owns action; no propagation to underlying pane |

`Placement` is chosen from actual width/height and minimum useful view size, not a different state machine for each terminal size. For example, a shell detail in an 80×24 terminal may use most of screen; in 150×45 it can be a lower sheet. Both render the same `ShellViewState` and maintain the same log anchor. Returning from full-body placement to sheet after resize must not recreate or discard state. A bottom view can present a nested picker/confirmation, but only the top receives input. Do not allow unlimited recursive dialogs; replace redundant views and track one request/target identity.

### 16.3 Footer content and priorities

Ordinary composer structure from the first document:

1. Conditional jump-to-tail affordance if detached, independent of current activity.
2. Status/notices row above top rule: goal active/time, important connection warning, update notice if relevant. Optional notices are low priority; truncate/hide before primary controls.
3. Top horizontal rule with optional right-aligned session title. Measure title by cell width; leave rule visible on left, clip title with ellipsis; no wrapping into transcript.
4. `❯` or ASCII `>` plus editor; continuation rows indent under text. Cap visible height, scroll editor internally; cursor stays visible.
5. Bottom rule.
6. Compact footer: permission mode/agent/model as configured, current task counts and context-specific hints. Optional second row (existing Margarita preference) for model/provider/context/project details when enabled and enough height.

Represent status as semantic segments with short/long alternatives, priority and action ID. For example, permission mode high priority; pending request high; interrupt hint when active; current target/connection high on remote; shell count medium when active; overview hint medium; update message low; context meter optional, can shrink from `124k / 512k (24%)` to `24%` or hide. Each segment declares visibility condition and exact width. Fit by choosing short variants and dropping lowest priority until width fits, then join with muted separators. Do not concatenate strings first then slice off final half of a dangerous status. No orphan separators. If key is configured differently, hints show actual binding from keymap. Mouse action hits reflect actual painted segments. Footer does not show `Esc to interrupt` in a context where Esc closes menu; generate local hint first, global hint if space and applicable. Active task view retains minimal connection/permission/request context as needed rather than all composer hints.

### 16.4 Overlay and request priority

An incoming server request is not simply `views.push(Question)` for every event. Maintain a per-session queue of authoritative unanswered requests keyed by ID. The active request is selected by consistent order and relevance. If current session has an urgent actionable question, display it as top focused view according to policy, retaining underlying draft and inspector state. If user is currently editing a draft, avoid using the same Enter press that triggered opening to immediately answer default; introduce transition key guard and clear pending chord state. Requests in other sessions mark overview/footer and can be opened intentionally; don't steal focus across servers by default. If a background request is withdrawn or already answered by another client, close/reconcile only its own view and notify; no stale submit. On response in flight, disable duplicate confirm, but allow navigation away if safe and preserve pending state. Advance to next valid request only after authoritative resolution or clear rejection. If a blocking permission cannot be dismissed at server level, Esc can minimize/view later with visible pending state, not silently answer no or lose it. Define whether request auto-promotes over a shell inspector (recommend preserve inspector underneath and show local urgent request on top, with explicit later access). Never hide an active request just because task sheet takes space.

### 16.5 Example transition sequence

User has a 9-line draft, cursor on line 3, detached transcript, diff selected on `src/lib.rs`. A shell is running. They press task-manager binding, select shell, open inspector. The original draft/editor remains in `ComposerState`; save focus and transcript anchor, compute bottom sheet height, restore transcript anchor. While reading shell output, a current-session permission arrives; push permission view, shell's independent scroll state remains. Approve with explicit key. Operation pending; do not dismiss until response confirmed or indicate pending and allow back. After resolution pop permission, restore shell detail with same output anchor. Shell finishes, update status and footer count, add chronological completion line to parent transcript but do not jump detached view. Escape pops shell to task list, Escape returns to composer with line 3 cursor, selection and undo state unchanged; diff selection unchanged. The next Enter is ordinary submit only when composer owns focus and key transition guard permits. This sequence should be an automated reducer + rendered-frame integration fixture, not left as informal expectation.

## 17. Composer, input, attachment and submission mechanics

### 17.1 Editor implementation choice

Ratatui does not provide a full editor. A maintained candidate is `ratatui-textarea` [R5]; verify compatible Ratatui versions and feature set. It can reduce work for multiline editing, movement and undo, but the integration must own input semantics, wrap/visual-row mapping, attachment ranges, focus, draft persistence and submission. Build a small adapter and run acceptance scenarios before deciding whether to keep it. If library doesn't support exact required cursor/inline marker/wrap behavior, implement a purpose-built prompt editor over UTF-8 text with grapheme-aware boundaries. Do not fork a large editor just to get one keybinding. `ropey` or another rope may be useful if huge pasted prompts/edits become a real need; a String or piece buffer with bounded prompt sizes and line indices is often sufficient. Choose based on actual workload, not anticipation that every prompt contains a million tokens.

`ComposerState` includes draft identity/revision, plain text (or typed segments), logical cursor offset, selection anchor, preferred visual column for vertical movement, undo/redo, history cursor and scratch draft, wrap plan, editor vertical scroll, attachment references, mode (normal vs shell), completion state, pending submission state and error. Cursor is source position, not just screen x/y. Convert through shared wrapping engine. Selection spans semantic source ranges. Moving Up/Down should navigate visual rows inside multiline draft when possible; at boundary and explicit history binding, recall history. Never steal Up when editing multiline text simply because cursor is first logical line but wrapped lower. Left/Right move graphemes; Ctrl+Left/Right word movement with documented rule; Home/End per logical/visual line configurable, Ctrl+Home/End as editor vs transcript context explicit. Delete/Backspace respect grapheme and attachment atom boundaries. Paste inserts literal text including newlines and normalizes line endings without accidentally triggering commands. Undo restores content and attachment marker consistency. Maintain selection highlighting and cursor when overlays close. Cursor set with `Frame::set_cursor_position` (verify version) only if focused and visible; hide for list/inspector. Visual editor uses top/bottom rules and internal scroll when height capped.

### 17.2 Keyboard behavior

Use configurable named actions rather than scattered `if event.code == ...` in widgets. For ordinary composer default Enter send when idle, queue while busy as existing Margarita preference; explicit steer and explicit newline actions (e.g. Shift+Enter where transmitted, Alt+Enter or Ctrl+J fallback). Do not rely on terminal transmitting Ctrl+Enter and Alt+Enter distinctly: Windows Terminal, macOS hosts, tmux and SSH can differ. Negotiate enhanced keyboard reporting only when supported, keep fallback and show actual key hints. A literal Enter in bracketed paste remains text. Escape first closes autocomplete, clears selection/mode or dismisses local view according to context, then invokes explicit interrupt if active in main session. Ctrl+C on selection can copy; otherwise local cancellation or explicit session interrupt/quit policy. Avoid implicit double submission from key repeats or transition from picker to composer. Do not reserve `Ctrl+B` globally when text editor or focused task list needs it for another action; keymap context determines which behavior. Bind transcript scroll/page actions separately even when composer has focus, without stealing normal cursor editing. Provide keyboard-only access for clicking footer segments and diff links.

### 17.3 Attachment and mention representation

Do not store attachments only as strings like `[Image #1]` and parse on send. Use structured draft parts/anchors compatible with shared core. For mentions that are plain displayed text, maintain source range and target identity, update ranges on edits and invalidate a mention if edited so it is no longer valid. For an attachment token treated atomically, keep stable attachment ID and display label; deleting token updates draft's attachment list with undo behavior. Large pasted content may display a compact chip while preserving exact payload, only if explicitly represented and expandable. Upload/read file asynchronously; mark attaching, ready, failed; no hidden blocking file read on input thread. Validate local path, size/type and allowed remote transfer policy. Remote session `@path` should use remote project search, not local `std::fs` enumeration. A local screenshot attachment requires actual supported transfer; do not pass `C:\...` to remote server as if accessible. User can remove/retry. Label model/server attachment incompatibility before submission. A dropped/evicted upload isn't a ready attachment. Attachment thumbnail/image preview optional with terminal image protocols and capability detection, but essential UX is text reference plus inspect/open/copy; no dependency on Kitty/sixel. Do not silently upload pasted images or files without intentional attachment action consistent with existing behavior.

### 17.4 Queueing, steering and draft admission

Use shared `ComposerAction` or equivalent command admission contract. The previous project history refers to `ClientCoordinator`, `ComposerAction`, draft disposition and core-consumer admission scenarios; verify actual current public API. Separate these stages:

1. User edits a draft identified by composite session key and revision.
2. Resolve action: Send, Queue, Steer, shell or slash dispatch. Validate model/agent/target/capabilities and attachments. Slash dispatch is separate from ordinary message queue.
3. Freeze submission payload and an operation ID; transfer/admit through shared coordinator. Do not erase newer edits if the user continued typing while earlier revision pending.
4. Show pending state from core. Clear or replace only admitted draft revision according to durable disposition, not on click/Enter alone. Retain recoverable draft on rejection or unknown. If server ack arrives late, reconcile with canonical message/inbox; do not duplicate optimistic user band and canonical message.
5. Queue is server/shared-core authoritative. Show queued messages in bounded panel above composer, with count and first few previews; expand list, edit/cancel/reorder only where supported. A queued user prompt is not yet an executed transcript message; display queue separately and move to chronology when canonical delivery occurs. Steered messages may be admitted differently; display state based on actual delivery. Avoid promising immediate interrupt or priority if protocol doesn't guarantee it.
6. While busy, default Enter queue if supported and configured; explicit steer uses separate action. If unavailable, tell user why and retain draft. Idle Enter send; if server state changes between key and admission, core determines outcome and UI handles it. Do not implement local retry by resending unknown operations after reconnect; use correlation/reconciliation to avoid duplicates.

OpenCode v2 `prompt/index.tsx` implements prompt commands, background action and keymap layers; `rows.ts` separates queued user entries from visible message rows [O2, O6]. That is important: queue presentation is not just printing another user band. Codex's composer and bottom pane are useful Rust examples [X11, X12]. Preserve our existing Margarita's send/queue/steer UX where it works, but remove brittle focus and input handling. Never queue slash commands like `/model`, `/compact` or `/status` as user text by accident. `/compact` may itself enqueue a **typed compaction operation** if server supports it; that is distinct from queuing slash text as a user message.

### 17.5 Draft history, external editor and shell mode

Keep prompt history scoped according to existing configuration (at least project/server distinction; consider session history separate from reusable project input history). Do not merge all remote projects into global recall without explicit choice. History navigation saves current scratch draft; returning past newest restores it. Don't add failed/unadmitted input as successful submission record. Redact sensitive strings according to history policy; user-configurable retention. External editor operates on a temporary draft representation and preserves structured attachment references; on return validate changes and avoid dropping attachment data silently. If editor exited without saving, retain original draft. Terminal mode restoration described in §4.1. Shell mode (`!` convention if supported) uses explicit indicator and target cwd/server; Enter invokes appropriate shared shell capability, not ordinary agent message. Escape leaves shell mode without deleting draft unless user intentionally clears. User shell command history can be separate. No local execution as hidden fallback when remote unsupported.

## 18. Commands, pickers, keymap and focus

### 18.1 Command registry

Build one registry of action IDs, labels, descriptions, category, aliases, arguments, availability and invocation kind. Local UI actions, shared client operations and server/custom commands must be distinguished. For static builtins use typed enum/action descriptors; for dynamic server commands use namespaced IDs and schema/metadata. Do not hardcode the entire server slash catalog and assume compatibility. Resolve exact aliases deterministically; if custom command conflicts with builtin show source and use clear precedence or disambiguation. Unknown command shows suggestions and preserves text; no silently forwarding unknown slash as normal prompt unless user explicitly wants literal. Support escaping/literal-leading-slash convention. Never execute arbitrary config strings as shell unless explicit supported feature.

```rust
struct CommandSpec {
    id: ActionId,
    name: String,
    aliases: Vec<String>,
    description: String,
    kind: CommandKind, // local view / shared operation / server command
    arg_schema: ArgSchema,
}
```

Availability is evaluated against current route, active target, permissions/capabilities, state and focus. Disabled entries may appear with reason rather than disappear mysteriously. Registry is used by slash autocomplete, command palette, help, settings keymap picker and contextual hint renderer. Do not create separate dispatch tables that disagree on `Ctrl+O`, `/diff` or `/model`. Keep server command metadata cached per connection/project, invalidate on change, handle offline known-but-unavailable. For `/compact <instructions>`, preserve remainder exactly per supported grammar. No regex over every line that executes slash text in fenced code or pasted multiline prompts. Only parse command at explicit command position and submit intent.

### 18.2 Completion UI

When cursor is in initial slash token, build matches by exact prefix, alias and optional fuzzy rank. Show label and short description, optional key hint; bounded visible list above editor. Selection stable by action ID when results refresh. Up/Down cycle or clamp, Tab completes token or opens argument picker, Enter behavior explicitly defined: if exact no-arg local command selected, execute; otherwise insert/complete selected token then let user enter required args; don't execute partial dangerous command by merely accepting suggestion. Escape closes completion and leaves text. If user moves cursor away or types whitespace after token, switch to argument completion if schema supports it; otherwise hide. For `@file` etc use same menu engine with asynchronous generation and source token range; stale result can't replace newer text. A menu does not consume keys once hidden, and first key after transition cannot simultaneously select and submit. Render disabled/empty/loading states with one quiet row, no giant modal for ordinary slash completion. On narrow terminal shorten descriptions first. Completion should not reflow entire history; its measured height changes viewport allocation and anchor restoration only.

### 18.3 Required command families

| Command family | Implementation behavior |
|---|---|
| `/help`, command palette, keymap | Local registry-driven list, search and current key bindings, no server turn |
| `/projects`, `/sessions`, `/new`, `/resume` | Route to overview/picker or shared create/attach; preserve draft and target identity |
| `/pair`, `/unpair`, server selection | Shared connection operations; clear connection identity, auth, confirmation for removal; don't discard remote sessions |
| `/model`, `/agent`, `/effort` | Capability-backed picker, selection sent to correct scoped shared state; persist defaults only intentionally |
| `/status`, `/config`, `/theme`, `/vim` | Local or scoped settings view, typed actions; no fake model messages |
| `/diff`, `/tasks`, `/transcript`, `/search` | Open/toggle local presentation surfaces, not new messages |
| `/compact` | Shared typed operation with optional prompt, queue status and authoritative compaction completion; no fabricated summary |
| `/goal` | Shared goal create/pause/resume/clear/status where supported; separate from ordinary turn stop |
| `/context`, `/usage` | Current authoritative usage/model context and rate data where available; unknown fields omitted/labeled |
| `/clear`, `/reset`, `/fork`, `/undo`, `/redo` | Only expose semantics actually supported; distinguish clear presentation from new/reset session and revert working tree; confirm destructive actions |
| `/export`, `/copy`, `/editor` | Local/remote target aware, async file/clipboard/editor operations, meaningful errors |
| `/quit`, `/exit` | Terminal cleanup and explicit detach/end semantics; don't kill remote sessions by default |
| Server/custom slash commands | Dynamic catalog, structured dispatch, arguments and capability; preserve provenance, no fake support |

Not every command name above is guaranteed by current OpenCode v2 or shared core; they are proposed UI action families and aliases. The implementation must feature-gate them against the actual shared API. Existing Margarita commands take precedence where preserving compatibility is useful. Verify with OpenCode v2 CLI documentation [O7] and keybind docs [O8], not v1 TUI code.

### 18.4 Focus hierarchy and key dispatch

Represent focus explicitly: modal, active bottom view, composer completion/editor, transcript selection/search, diff file list/body/divider, overview list/editor/filter, or passive status. Keep route separate from focus. Key processing order: terminal lifecycle emergency actions as appropriate; active modal/view first; local completion/editor; focused pane; route-level/global action only if unconsumed and allowed. A reducer receives semantic `Action`, not raw key in every widget. `ActionResult::{Handled, Ignored, Effects, Transition}` can encode consumption. Unhandled local keys may propagate, but confirmation/permission/question views should consume dangerous keys or explicitly block propagation. On focus/route change reset multi-key chord state, pending ambiguous escape/leader state and repeat guard. Codex documents this issue in bottom pane view transitions [X11]. Support key sequences with timeout where useful, but keep basic controls single chord; don't delay ordinary typing while waiting for ambiguous global command. Reject or warn about conflicting bindings in same context; allow same key in different contexts.

Suggested context examples (not immutable defaults):

| Input | Composer | Transcript | Diff | Task/shell/question view | Overview |
|---|---|---|---|---|---|
| Left/right | Move cursor; empty explicit overview affordance only | Horizontal code scroll or navigation | Horizontal diff / focus | Back only if list/detail advertises it; free-text editor moves cursor | Navigate filters or list; editor moves cursor |
| Up/down | Visual rows/history, autocomplete first | Scroll rows | File select or diff scroll | Select option/job or log scroll | Select row or editor motion |
| Enter | Send/queue or accept completion | Expand/inspect selected item | Open file/hunk | Select/submit explicit answer only | Open selected session or submit new draft depending focus |
| Esc | Close menu/selection/mode first, then interrupt if active | Clear selection/return focus | Close full viewer/return focus | Back/dismiss according to request policy | Return to previous session |
| Ctrl+End | Explicit jump to transcript tail (choose keymap precedence) | Follow tail | Local end unless global action explicit | Follow output if shell focused | End of list if focused |
| Ctrl+O | Detailed transcript action | Toggle same | Context-specific/global toggle if safe | Local binding first | Help/explicit action only |
| Ctrl+B | Background blocking tools if supported | Same route action if enabled | No accidental process control | Explicit target operation if supported | No background wrong session |

Mouse hit-test regions carry semantic target and action, not just list indices. On click focus selected surface; distinguish selection click from activation double-click/Enter where destructive. Wheel over inspector output scrolls that output, over transcript scrolls transcript. Drag divider uses capture until release; selection drag maps source ranges. Optional mouse capture means host terminal selection may need Shift bypass or explicit toggle; document host differences. Do not claim all terminals allow same bypass. Provide keyboard equivalent and copy action. Terminal host tabs/window borders are external; don't fake them. Use terminal title updates only sanitized bounded text, optional and restored where possible.

## 19. Requests for user input, permissions, plans, goals and status

### 19.1 Typed user questions

Adapt shared request object to `QuestionViewState` keyed by `(session, request_id, revision)`. It includes prompt text, description, answer options with stable IDs, single/multi choice, free-text field if allowed, validation, current step if multi-question, and local selections. Do not parse assistant prose into fake question UI. Display title, readable wrapped question, options with selection marker and optional help text, explicit confirm action, back/next for multi-question and current step count. Use actual schema to determine whether free text permitted, multiple selections allowed, required answer, and labels. Options can be long; viewport inside sheet or full body. Use dedicated editor state for free-text answer, never overwrite main composer. Multi-choice Space toggles, Enter confirms only where documented; avoid default-select dangerous yes automatically. On small terminal scroll description/options without hiding current selection and confirm/cancel hints. Mouse equivalent.

When submit, validate locally, dispatch shared reply with exact IDs and payload; don't append fake user message unless canonical response appears. Track pending response, block duplicates, handle withdrawn request, disconnected target, server rejection and stale revision. If server expects skip/cancel, expose explicit supported action. Closing view is not answering. Keep unanswered question marker visible. If child or remote session is target, show that prominently. Record a compact historical question/result only from authoritative data or durable local event policy; don't leak hidden answers in preview if sensitive. One session can have multiple pending requests; resolve one without accidentally consuming next. If same request reappears on reconnect, restore local draft/selection only if options/schema revision matches; otherwise require new selection.

### 19.2 Permissions and approvals

Differentiate permissions from user questions. Show tool/action description, scope, actual command/path/resource and current permission policy. Include risks/details supplied by shared server; never mark an approval safe just because tool is named read. Options reflect actual backend (e.g. allow once, allow scope, deny) and policy restrictions; if server only allows once, do not invent allow-always. Highlight durable rule changes and exact scope. Do not hide full relevant command behind truncation without inspect; confirmation should not require scrolling through megabytes, but full request available. Default focus safe/neutral based on explicit policy; Enter only after deliberate selection, not automatic allow. A reject/deny is different from dismissing view and from interrupt. Persist rules through shared config/API, not local UI file unless explicitly owned. A UI request state cannot override managed permission policy. On error show request still pending if so. If another client answered, reconcile and don't send duplicate. If multiple requests share tool group, visible group blocked count matches actual requests; no silent permission loss in compact mode.

### 19.3 Goal and plan/task list

Goal state is authoritative and distinct from active turn. Status strip may show `◎ /goal active (58m)` with elapsed time if start known; goal pause/clear/resume controls are explicit actions. Esc interrupts current turn but must not silently pause/delete persistent goal (a previous Margarita bug). If shared core does not support persistent goal, don't emulate by repeatedly sending prompts; expose unavailable. A goal can be active while turn idle; footer shows that accurately. Historical goal changes record source/time if available. Plan mode is agent/permission policy, not UI view. Task checklist (model todo/plan) is separate from process manager; optional toggle shows bounded list of actual task states, not automatically inferred steps from prose. Implement `PlanView` with items stable IDs/status, completion count, expand/collapse and read-only unless supported edit; use same bottom/side allocation and keep ordinary transcript visible. Do not add a permanent TODO sidebar unless user preference.

### 19.4 Compaction, context meter and usage

Distinguish pending compaction operation, running, completed, failed and unknown if shared protocol proves them. `/compact` typed request may be accepted before execution; render pending marker in queue/status; do not insert `Conversation compacted` at admission. On completion show historical compacted boundary and summary if available, `Ctrl+O`/expand for detail; previous history still accessible according to retention. If only context size drops, not proof compaction. Context meter uses actual tokens/capacity from model/session and labels unknown or estimates; do not calculate from character count and display exact percentage. Show model/provider identity and current selected effort, separate requested vs effective if pending. Usage view can show input/output/cache tokens, context window, rate limits and costs only when source provides valid data; no fabricated quota resets. Context meter click opens status/usage, keyboard action available. Large context not cause UI render work (see §8). If provider reports changed capacity after model switch, update meter revision accordingly. A model switch may affect future prompts, not retroactively label historical assistant messages.

## 20. Config, pickers, status, themes and discoverability

### 20.1 Separate UI config from OpenCode config

Use existing shared client configuration for server connections, auth, model defaults, permissions, MCP, agent definitions and harness settings as appropriate. Marg-rs owns TUI appearance and interaction preferences. Do not write OpenCode v1 JSON paths or assume Claude's settings file structure. OpenCode v2 current config/keybind docs [O8, O9] identify its own CLI/config conventions; marg-rs can offer compatible actions without pretending it is OpenTUI. Establish explicit layering for UI config: compiled defaults, user file, optional project UI overrides (only if desired), CLI flags/session overrides. Document precedence and provenance per field. Project files may be untrusted; don't allow arbitrary executable status commands/keymap shell macros from an untrusted repo automatically. Resolve platform config location with appropriate library/OS convention, or shared existing location if deliberately chosen. Use a versioned schema, typed serde parsing, useful validation error paths, migration for renamed keys, preserve unknown fields where appropriate without silently dropping user data. Atomically replace files (temp in same directory, flush/rename as supported, Windows replacement semantics considered); don't overwrite malformed input with defaults automatically. Async I/O; failed persistence leaves UI showing unsaved/error and old on-disk state intact. Apply UI-only changes locally, shared setting changes through authoritative core. If managed/server scope is read-only, display why. Reload on explicit command or debounced validated file watcher; changes to theme vs keymap vs geometry invalidate only appropriate cache/state.

### 20.2 UI preference inventory

Recommended config fields, not final serialization names:

- Theme: inherited terminal/light/dark/explicit palette, ANSI fallback, glyph set, syntax theme, high contrast, animations on/off, spinner glyph/verb set (localized), optional cat header.
- Transcript: default compact/detailed, per-category grouping/visibility, reasoning display if available, preview lines/bytes, code wrap vs horizontal scroll, blank-line policy, timestamp/turn duration visibility, search scope, mouse selection/copy behavior.
- Layout: diff auto/show/hide, preferred width, minimum constraints, divider resize, optional second status row, editor max height, compact inspector fallback, overview grouping/filter/order, sticky follow policy.
- Composer: queue default, explicit steer/newline bindings, history scope/retention, vim mode, external editor, paste handling, attachment limits (respect server cap), draft recovery.
- Keymap: named actions per context, chord leader and timeout, terminal capability fallback, mouse enabled, shortcut help. Never hardcode hints apart from rendering actual resolved bindings.
- Status: fields/order, context meter, update notices, title notifications, optional custom status provider (later, opt-in and bounded).
- Connection/display: remembered servers/default target from shared config, local/remote group preferences, stale indicators, connection reconnect notices. Secrets handled through correct shared credential storage, never in exported UI diagnostics.

### 20.3 Config/status interface

A tabbed settings route/modal with Status, Appearance, Input/Keymap, Layout, Connection/Server, and optionally Advanced. `/status` opens read-only status tab; `/config` opens settings tab. Do not require tabs across narrow width: use vertical list or compact current-tab label and next/prev. Status shows active server/project/session, connection epoch/status if useful, current model/effort/agent, context, permission mode, active goal/task counts, config provenance and versions; hide secrets. Appearance list offers preview via local temporary theme; Apply/Save persists, Esc discard/revert unless explicitly immediate setting. Clear indication whether setting affects current session, future sessions, project or global. Boolean toggle, enum selection, numeric input and key capture have typed validation. Keymap capture ignores key-up and uses dedicated mode; Esc cancels capture, conflict explained. A config modal can be nested picker but preserve unsaved settings draft. If remote config updated by other client, show conflict/reload instead of silently overwriting. Model/agent/effort picker outside config uses same generic `PickerState` (filter, list, selection ID, disabled reasons), populated by shared catalog. Mark current selected model and recent/favorite items; provider groups, not giant list with random sorting. On selection, confirm shared operation; if failed, retain actual current. Do not make users browse config to change model quickly; clickable footer and keybindings. Availability/effort list should be model-specific from shared metadata, not assumed all models share high/low options. Use same picker for scope/server/project where appropriate, with separate typed target.

### 20.4 Custom status line and updates

First implement built-in configurable fields. If adding executable custom status line, keep separate from core footer and make explicitly user-trusted. Run asynchronously on relevant state change with debounce and timeout, bounded stdout, no direct terminal escape, cancellation on session change, no secrets in payload, no overlap every frame. Prefer declarative format string for ordinary needs. If update notice desired, use actual version check with reasonable cache and offline behavior; no updater invocation without user action. Notice low priority and hide when width insufficient. Never show `Update available` from stale cached version as current without labeling. Terminal title from selected session/project and counts, optional. All arbitrary user/server text sanitized for escape controls. Help view derives from registry and current terminal capabilities; contextual `?` should not steal literal question mark in composer. Provide `/help` and explicit key binding. Discoverability is important because minimal UI depends on keyboard actions; a hint can be compact but must be true.

## 21. Selection, copying, exporting, images and terminal-specific rough edges

Fullscreen alternate screen changes copy behavior. If mouse capture enabled, terminal's native selection may be intercepted; implement application selection using hit maps and semantic source ranges, with keyboard select message/block and copy action. Distinguish copy visible rendered text (including preview marker if selected) and copy full source/output, which can load retained data and report unavailable parts. For transcript selection across variable-height blocks, keep source endpoints with canonical ordering, not screen rectangles that break on scroll. Drag autoscroll bounded and frame-scheduled. Highlight selected row ranges at paint without reparsing text. For code/diff copy offer raw patch/line without line numbers or presentation marker when intentional. Clipboard via reviewed cross-platform library such as arboard, optional OSC 52 on supported remote terminal with size/capability limits; no raw OSC injection from untrusted model text. Clipboard failures displayed, no false success. Mouse selection must not open a link on release after drag. Right click can paste or context action per explicit preference; terminal behavior differs. Image clipboard attachment requires explicit user action and safe transfer. Exports should be generated from canonical data asynchronously with scope, redaction and missing-history notice; support plain Markdown/text and structured data only if needed. For remote path export distinguish local destination vs remote write. Do not leave terminal raw while invoking host file picker/editor if unsupported.

### 21.1 Terminal compatibility checklist

- Windows Terminal: key press/repeat/release, bracketed paste, Ctrl+Enter/Alt+Enter fallback, resize at maximized/restored widths, CRLF paths and stdout, Windows clipboard, optional ConPTY behavior only for actual PTY feature.
- Linux: common GNOME terminal/PTY hosts, tmux/SSH, mouse capture, Ctrl+C, suspend/resume, alternate screen restoration, clipboard under Wayland/X11 capability. Do not require KDE.
- Unicode: CJK, combining marks, emoji, ASCII fallback, narrow terminal. Theme contrast under different host backgrounds and transparency.
- Non-TTY: fail with useful message or explicit noninteractive/export mode rather than enter raw mode. Terminal IO error restores where possible.
- Resize storms: coalesce geometry updates, no repeated full transcript wrap; preserve selection and focus. Minimized/zero area no underflow and no panics.
- Focus reporting absent: no assumption terminal has lost focus; render normal. Keyboard enhancement absent: fallback actions still usable. Terminal host selection bypass may vary; document supported behavior.
- Security: sanitize ESC, bidi/control characters where they can obscure paths/commands, hyperlink scheme validation, no raw untrusted bytes into host; secrets redacted where appropriate. Display path/cmd accurately enough for approval (avoid sanitization that silently changes meaning; visibly escape unusual characters).

## 22. Performance and correctness strategy: make the ordinary day smooth

Do not start by optimizing Ratatui's backend or replacing `Buffer::diff` with a custom renderer. Main risks are application-level: rebuilding all history, allocating styled strings per token, wrapping giant outputs, scanning all sessions each tick, unbounded cache, synchronous Git/file/network/clipboard work, reflow on animation, and stale async results. The design above addresses those explicitly. A viewport frame still paints visible terminal cells, which is appropriate; terminal I/O grows with changes in screen cells, but no guarantee that scrolling a full viewport updates only one row of terminal output. Don't implement terminal scroll-region tricks before correctness and host compatibility. A custom backend may eventually improve large-screen repaint or synchronized updates, but only after profiling. Crossterm synchronized-update support can be investigated as optional, capability-aware flicker reduction; ensure end-update is sent even on error. It isn't a substitute for bounded projection/layout and must not be assumed universally supported.

### 22.1 Work budgets and diagnostic instrumentation

| Operation | Expected scaling property | Detect regression |
|---|---|---|
| Spinner/timer paint | Visible cells + small status calculations | Count block layout cache misses on pure tick; should not reparse history |
| Stream append | Changed part, active group and visible tail only | Track source bytes parsed/wrapped and rows invalidated per update |
| Scroll one page | Nearby block layout and visible slices | Trace blocks measured, no full-message clone or total-history scan |
| Session switch | Metadata + tail/anchor page readiness | Trace time to first useful frame, network vs projection vs layout separately |
| Resize | Visible/nearby new-width layouts, not all old history | Log layout generations, canceled stale jobs and memory |
| History prepend | New page + boundary group reconciliation | Stable block IDs, anchor restored, old cache remains usable |
| Diff update | Changed scope/file revision, selected file parse/preview | No Git/read on animation; stale result checks |
| Background output | Incremental line index and visible tail | Memory retention bounded, no repeated whole log copies |
| Overview age tick | Visible row metadata, no full sorting | Selected key stable, no per-tick remote query |
| Permission/question | One request state and layout | Draft preserved and no extra sends under repeated keys |

Use debug tracing around reducer, projection, layout, prepare, draw/backend flush and worker queue. Record session/history sizes for diagnosis without logging user prompts or secrets by default. Make counters optional, not a permanent UI. Use a reproducible fixture and real manual use, not an arbitrary FPS target or synthetic benchmark as sole success. The user's stated priority is real concurrent long-context sessions; tests are regression safeguards, not proof of production performance. A useful stress fixture can generate many messages, giant logs, mixed Unicode, group boundaries and event bursts at controlled rates; it should expose O(history) work and memory growth. Compare release builds on actual Windows/Linux hosts and identify bottleneck before optimizing. No claim that uncompiled pseudocode meets a specific frame rate.

### 22.2 Tests at the right layer

1. Pure text tests: grapheme widths, wrapping, clipping, source mappings, hanging indents, tabs, long unbroken token, ANSI sanitization, Markdown incomplete/final reconciliation, diff line numbers and style role assignment.
2. Projection tests: deterministic grouping, incremental vs fresh hydration equivalence, late tool completion, duplicate event, failure/pending promotion, queued user suppression, compaction boundary, child links, unknown tool, pagination across open group, short assistant followed by tool. Rebuild and incremental projection must yield equivalent semantic order for same canonical state.
3. Viewport property tests: arbitrary block heights, prepend, resize, collapse, deletion, anchor resolution, tail clamp, logical row beyond u16, independent pane scrolling. For known small fixture compare anchor-relative implementation against a simple full-layout reference; the reference is test-only, not production. Property tests with random valid operations detect index/height bugs. Test cold cache and partial layout availability, not only warm cache.
4. Reducer/interaction tests: all footer transitions, request withdrawal, key repeat guard, focus, Escape semantics, shell stop ack vs finish, overview selection by key, detach/reattach, draft revisions and admission unknown, reconnect stale generation, queue vs steer, slash dispatch, remote identity collision, config apply/reject.
5. Ratatui `TestBackend` snapshots: render at 160×48, 120×30, 80×24, 50×18 and pathological sizes; assert lines/styles/cursor/hit regions. Golden examples based on first reference screenshots, not exact Claude branding. Test light/dark/ASCII fallback, no stale cells after overlay close, long path truncation, full-row diff/user backgrounds, no text beyond panel. Snapshots complement semantic assertions; don't accept huge blind snapshot updates.
6. Fake shared core integration: simulate two servers, root and child sessions, background jobs, history pages, reconnect epochs, questions, diff revisions, delayed command acknowledgments and failure. Assert effects go to correct target; no local second protocol path. Prefer existing core-consumer fixtures to duplicating server mock logic. Add an adapter contract test against real shared crate exports. If core lacks capability, fixture should prove unavailable path rather than mock imaginary success.
7. Actual terminal/manual validation: keyboard modifiers, copy/paste, resize, mouse scroll, native selection, terminal restoration, long-running jobs, actual OpenCode v2 session and remote server. Test multiple concurrent sessions and hours-long usage on user's workstation. Record exact versions and any limitations. No claiming terminal-specific behavior from TestBackend alone.

### 22.3 Required end-to-end scenarios

| Scenario | Pass condition |
|---|---|
| Ordinary coding session with hundreds of calls | Compact groups and notable previews appear in canonical order; full detail accessible; no missing short replies |
| Huge context, rapid token stream, old transcript scrolling | User input and wheel remain responsive; detached anchor stable; no full-history work per token/tick |
| Long shell backgrounds and parent turn ends | Composer usable; correct live shell count; open inspector while running; completion line once; stop accurately handled |
| Multiple parallel child sessions | Parent compact; open child transcript live, question targets child; return preserves parent state and draft |
| Wide diff and narrow resizing | Panel auto policy respected; narrow full viewer; selection/anchor stable; no overlap with footer |
| Agent asks permission during shell inspector | Question/permission owns input; original draft, inspector and diff remain; no double reply or implicit send |
| Queue, steer, compaction, goal | Each typed operation targets correct session; queued text not executed prematurely; Esc doesn't pause goal; compaction status proven |
| Overview across local and remote | Machine/project distinction, needs-input markers, stable selected row, new-session target explicit, no accidental stop on navigation |
| Reconnect and stale responses | Unknown state labeled, no duplicate prompts/results or lost drafts; old-generation response ignored |
| Very long log/diff, binary and CRLF | Bounded rendering; correct row/gutter, full output as available; no escape injection or `u16` overflow |
| Config and keymap edits while draft exists | Apply/rollback clear, current resolved hints, no silent model/permission change or lost draft |
| Quit and external editor | Terminal restored, explicit detach vs stop, no unintended remote cancellation |

## 23. Implementation sequence and bounded deliverables

Build vertical slices rather than recreating the entire interface in one controller and trying to optimize it afterward. Each stage must leave a usable or testable artifact, preserve existing shared client behavior, and avoid committing fake protocol support. Dependencies below are purposeful; later features use the same primitives rather than reimplement them.

### Stage A — Verify shared-core contract and establish a runnable shell

**Deliver:** inspect actual Sandcat workspace/crate exports and independent core consumer; map canonical session/messages/parts, requests, inbox/draft dispositions, history pagination, remote identity, diff, job/background, child links, goals and configuration APIs. Record supported/missing/unknown capabilities and exact source references in implementation `docs/`. Add direct Rust dependency with compatible versions, a small bridge, terminal guard, one input source, reducer and fake-clock/test backend skeleton. Open real local OpenCode session using shared core, show truthful title/status and minimal composer.

**Avoid:** adding separate HTTP/SSE client, copying Sandcat desktop controller, claiming every feature exists, importing GPUI into Ratatui, implementing remote process manager. Keep Rust style guide and documented module boundaries. Resolve licensing before copying any upstream code; use references and independent implementation by default. **Regression traps:** partial init terminal broken, blocking startup on full history, cross-server ID collision, sending prompt twice, no draft recovery on rejection.

### Stage B — Text engine, semantic transcript and virtual viewport

**Deliver:** shared cell width/wrap/source map, theme roles, basic user/assistant/header/group/tool blocks, canonical projection and stable IDs; anchor-relative viewport, tail-first loading, pagination, cache budgets, follow/detached state, jump indicator; incremental live tail and basic detailed toggle. Build fixtures with very large history and partial updates. Demonstrate scroll and resize before investing in visual polish.

**Avoid:** giant `Paragraph`, `Vec<String>` as canonical history, global `u16` row, full rebuild on token/tick, blanket cache invalidation, measuring full history on session switch. **Regression traps:** short messages vanish, group boundary duplicate, old anchor jumps on prepend/resize, composer shifts due to row count mismatch, giant block bypasses virtualization.

### Stage C — Composer and bottom stack

**Deliver:** editor adapter or purpose-built editor, Unicode cursor/selection, multiline and capped height, history, attachments/mentions, actual shared admission integration for send/queue/steer, queue preview and typed slash registry. Permanent draft state, bottom view stack and focus routing, dynamic hint composition, keyboard fallback, task manager placeholder backed by truthful data. Implement question/permission views early because they validate focus and draft safety.

**Avoid:** one global Escape handler, replacing editor state when modal opens, optimistic success without ack, raw slash queue, unbounded autocomplete, UI-side resend after unknown. **Regression traps:** Enter repeat selects and sends, attachment marker offset invalid after edit, stale request reply, question arriving while draft/inspector open, remote target wrong.

### Stage D — Tool, diff and output presentation

**Deliver:** typed tool classification and fallback, activity groups with error/blocked counts, write/patch previews, incremental syntax and patch model, source/output inspectors, shell job manager and background controls based on verified capabilities, output log row provider, independent scroll and completion records. Wide diff panel with responsive fallback, selection/scope/revision, shared source truth and async refresh. Implement actual visual grammar from screenshot cases S01/S05/S06/S09.

**Avoid:** second process manager, synchronous Git in frame, attributing shell changes to agent without proof, flattening ANSI output as terminal commands, clone full output per view, separate patch implementation in pane and inline. **Regression traps:** shell stops when closing view, completion duplicates after reconnect, diff counts incorrect after rename/revert, old patch replaced by current disk, narrow pane forces unreadable input.

### Stage E — Overview and child navigation

**Deliver:** root overview route, local/remote filters and project grouping, stable selection, pagination, separate new-session draft, fast attach/return using shared runtime, child links and reused transcript renderer, per-session anchor/draft/diff/inspector state, pending input markers. Verify multiple concurrent real sessions and independent consumer correctness.

**Avoid:** treating children as root projects, killing session on detach, loading all histories before showing overview, applying action to currently selected UI session instead of captured target, path-based identity alone. **Regression traps:** focus loss during session update, selection jumps on age tick, old remote response affects new view, hidden session question lost, session switch slow proportional to history.

### Stage F — Configuration, refinements and full manual gate

**Deliver:** settings/status/model/agent/effort/usage views, validated persistence, keymap and contextual help, themes/ASCII, animation scheduler and reduction, copy/search/export, optional custom status if deliberately supported, terminal compatibility. Run all §22 scenarios, fix actual interaction regressions. Compare visually against first document and Codex/OpenCode references; remove visual clutter, ensure padding and alignment, not simply add more widgets.

**Avoid:** premature custom backend, optimization by deleting history, permanent metrics pane, rewriting shared core solely for UI cosmetics, copying GPL/AGPL code without license compliance. **Regression traps:** unsaved config lost on reconnect, hints wrong after keybind change, resize with overlays, animations keep CPU busy idle, external editor leaves terminal raw, color/Unicode fallback hides state. Ship only when ordinary work is usable; performance is validated by actual usage alongside regression tests, not by a synthetic number.

### 23.1 What must not be deferred as polish

Stable identities, anchor-based scrolling, draft retention, request targeting, replay deduplication, unknown states, truthful diff scope and terminal restoration are foundational. They cannot be repaired cheaply after a monolithic controller is written. Visual refinements (cat artwork, verb list, exact colors, optional status fields) can be improved later, but basic spacing, readable narrow layout, focus and progressive disclosure need to be present from first useful vertical slice. The eventual shared-core architecture is the reason for marg-rs: the TUI must prove it consumes the same client functionality as Sandcat without reintroducing a second harness. This document does not require an unnecessary second general-purpose UI framework or an independent terminal emulator.

## 24. Research references and transfer notes

All links below are source/documentation references, checked or retained from the first reference as noted. Moving branches may change. Pin exact commit/release in engineering work before depending on API names. Source excerpts in the implementation are original proposed pseudocode, not copied code. The most important verified implementation findings are deliberately narrow: Ratatui is a cell renderer; Codex owns transcript/reflow/frame scheduling and bottom view stack; OpenCode v2 projects grouped rows, mounts a tail window and restores semantic anchors; their public code is not a guarantee of our desired interaction correctness. Research date 28 November 2026.

### Ratatui and terminal primitives

- **R1 — [Ratatui Terminal API](https://docs.rs/ratatui/latest/ratatui/struct.Terminal.html).** Fullscreen/inline/fixed viewport behavior, draw lifecycle, resize buffer reset and insertion above inline viewport. Use normal fullscreen draw first. [Ratatui crate](https://docs.rs/ratatui/latest/ratatui/).
- **R2 — [Paragraph API](https://docs.rs/ratatui/latest/ratatui/widgets/struct.Paragraph.html).** Wrapping and limited scroll coordinates; appropriate for small text, not a full long-history virtualizer.
- **R3 — [Widgets](https://docs.rs/ratatui/latest/ratatui/widgets/) and [StatefulWidget](https://docs.rs/ratatui/latest/ratatui/widgets/trait.StatefulWidget.html).** Buffer rendering, local widget state, stock primitives. [Widget trait](https://docs.rs/ratatui/latest/ratatui/widgets/trait.Widget.html).
- **R4 — [Crossterm event API](https://docs.rs/crossterm/latest/crossterm/event/index.html).** Raw mode, one event-reader mechanism, mouse/focus/paste events. Do not mix stream/read/poll. [Crossterm backend source](https://github.com/ratatui/ratatui/blob/main/ratatui-crossterm/src/lib.rs).
- **R5 — [ratatui-textarea](https://github.com/ratatui/ratatui-textarea).** Maintained multiline editor candidate, not selected irrevocably. Verify dependency and required semantics.
- Additional library candidates (not tested in this research): [unicode-segmentation](https://docs.rs/unicode-segmentation/), [unicode-width](https://docs.rs/unicode-width/), [pulldown-cmark](https://docs.rs/pulldown-cmark/), [syntect](https://docs.rs/syntect/), [similar](https://docs.rs/similar/), [arboard](https://docs.rs/arboard/), [Tokio](https://docs.rs/tokio/). Select compatible versions and audit features/license rather than assume these are required dependencies.

### Codex CLI — current Rust TUI (`main`)

- **X1 — [chatwidget.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/chatwidget.rs).** Main conversation state and active/live history concept (first reference X01; rechecked source result).
- **X2 — [history_cell/messages.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/history_cell/messages.rs).** First reference: user/assistant history cells and streaming tail. Useful for message-specific render separation.
- **X3 — [tui.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/tui.rs).** Custom terminal integration, event broker, alternate screen, draw channel and `FrameRequester`. Do not infer stock Ratatui alone implements Codex's history behavior.
- **X4 — [app/owned_transcript.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/app/owned_transcript.rs).** `PreparedConversation` / `PaintedConversation` and explicit visible-frame follow-up. Reference for separating paint from effects.
- **X5 — [tui/frame_requester.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/tui/frame_requester.rs).** Dedicated frame scheduling module (current path under `tui/`, not root `src/frame_requester.rs`).
- **X6 — [status_indicator_widget.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/status_indicator_widget.rs).** Activity indicator reference; exact cadence in this spec is ours, not copied.
- **X7 — [transcript_reflow.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/transcript_reflow.rs).** Dedicated reflow state, reset on discarded transcript, cached visible history rows. Also [chatwidget/rendering.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/chatwidget/rendering.rs).
- **X8 — [exec_cell/mod.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/exec_cell/mod.rs), [model.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/exec_cell/model.rs), [render.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/exec_cell/render.rs).** Retained first-reference sources for tool execution model and bounded grouped output presentation.
- **X9 — [diff_render.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/diff_render.rs).** Separate diff rendering module.
- **X10 — [app.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/app.rs).** Dedicated agent overview/navigation/thread routing, side-pane and history modules visible in current source. Avoid importing app-server-specific assumptions into OpenCode.
- **X11 — [bottom_pane/mod.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/mod.rs).** Persistent composer, transient view stack, top-view input, pending approval/questions and chord-reset behavior. Key direct precedent for §16.
- **X12 — [bottom_pane/chat_composer.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/chat_composer.rs), [footer.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/footer.rs), [slash_command.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/slash_command.rs), [keymap.rs](https://github.com/openai/codex/blob/main/codex-rs/tui/src/keymap.rs).** Composer, command definitions, contextual hints and actions; retained first reference plus current footer/keymap search results. Do not reproduce entire Codex UX.

### OpenCode v2 — current OpenTUI (`dev`, `packages/tui`)

- **O1 — [routes/session/grouping/session.ts](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/grouping/session.ts).** Group projection and `projectEntries` batch hydration. Use analogous Rust semantic projection; not v1 paths.
- **O2 — [routes/session/rows.ts](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/rows.ts).** Message reduction, filtering queued entries, stable keyed reconciliation, pending permissions and completing group boundary after history sync. Direct evidence for separating projection/admission from rendering and preserving identity through prepends.
- **O3 — [routes/session/index.tsx](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/index.tsx).** Tail-first mounting, initial budget of 40 rendered entries and backfill chunks of 60 in inspected source; `restoreScrollPosition` uses target + screen y and mounts around anchor. These numbers count rendered entries, not terminal rows; don't copy as our budget. Also separate navigation and find helpers, responsive session route.
- **O4 — [routes/session/mount-budget.ts](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/mount-budget.ts).** Weight depends on collapsed/expanded groups. Evidence that simply counting raw messages is insufficient for bounding layout.
- **O5 — [routes/session/message-parts.tsx](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/message-parts.tsx).** Typed tool presentation and generic fallback, retained first-reference analysis.
- **O6 — [component/prompt/index.tsx](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/component/prompt/index.tsx).** Prompt editing, structured mention parts, layered actions; verified `session.background({sessionID})` for blocking tools and dialog focus ownership. Server supports what actual capability proves; this source alone does not prove per-job stop or complete shell history.
- **O7 — [OpenCode TUI docs](https://opencode.ai/docs/cli/tui/).** First reference v2 CLI interaction reference; consult current exact command support during integration.
- **O8 — [OpenCode keybinds](https://opencode.ai/docs/cli/keybinds/).** Context-specific configuration, retained first reference.
- **O9 — [OpenCode config](https://opencode.ai/docs/config/).** Harness settings, v1 migration distinction, retained first reference.
- **O10 — [app.tsx](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/app.tsx), [routes/session/sidebar.tsx](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/sidebar.tsx).** First reference's application/sidebar comparison; not required to port layout machinery verbatim.

### Claude Code — visual/interaction contract, not source implementation

- **C1 — [Interactive mode](https://code.claude.com/docs/en/interactive-mode).** Reopened current documentation for input, transcript, diff/tasks and background controls.
- **C2 — [Agent View](https://code.claude.com/docs/en/agent-view), [Subagents](https://code.claude.com/docs/en/sub-agents).** Retained first reference; independent root sessions vs child task contexts.
- **C3 — [Commands](https://code.claude.com/docs/en/commands), [Keybindings](https://code.claude.com/docs/en/keybindings), [Terminal configuration](https://code.claude.com/docs/en/terminal-config).** Retained first reference for discoverability and terminal constraints.
- **C4 — [Settings](https://code.claude.com/docs/en/settings), [Settings reference](https://code.claude.com/docs/en/settings-reference), [Status line](https://code.claude.com/docs/en/statusline).** Retained first reference; inspiration, not a config schema for OpenCode.
- **Local companion:** `tui-interface-reference.md`, §§1–20, particularly §1 screenshot evidence S01–S10, §§3–14 presentation/interaction, §§15–16 upstream comparison and §18 Margarita presentation contract. `claude-code.txt` was the starting brief for that document. This implementation spec resolves design choices in §6 and §16 where the reference described alternatives. It does not claim screenshot-derived animation durations or proprietary implementation knowledge.

### What to borrow, and what not to borrow

| Reference | Borrow | Deliberately implement differently |
|---|---|---|
| Ratatui | Standard cell renderer, layout primitives, terminal backend, test backend | Own variable-height transcript, rich text, editor semantics and focus. No giant widget or custom backend at outset. |
| Codex | Explicit live/history separation, bottom-view retention, frame scheduling, diff module, thread routing | Fullscreen app-owned virtual transcript from outset, our own compact grammar, shared OpenCode core rather than Codex server. Don't import custom terminal stack wholesale. |
| OpenCode v2 | Semantic grouped projection, stable keys, tail-first mounting, anchors, typed tools, real background and queue semantics | Native Rust visible-row layout, per-session cache and explicit focus; richer compact footer and diff view per our contract. Do not port Solid/OpenTUI or confuse with v1. |
| Claude Code | Quiet visual hierarchy, progressive disclosure, shell/task detail, responsive overview, status and turn markers | Our actual capabilities, cat/branding, multi-server projects, explicit queue/steer, wide diff default and independently implemented interactions. |

The acceptance criterion is a refined, usable coding terminal whose transcript remains readable after hours of real work and whose client behavior remains consistent with Sandcat. This requires deliberately engineered state ownership and interaction, not merely replacing the renderer library.
