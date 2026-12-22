# marg-rs — bounded interface parity and refinement plan

**Baseline:** 29 November 2026  
**Target:** `estyseesghosts/sandcat` at `1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f` (`margarita/` and `core/`)  
**Reference client:** `estyseesghosts/margarita` at `fe212134632c198b65c69b723a318c6e42823b9b` (TypeScript / OpenTUI)  
**Primary design-engineering reference:** the user-provided `ui-interface-audits.zip` (nine studies of another React/Ink-based agent CLI). The ZIP is **not** an audit of Margarita itself, and its implementation details are not a specification of OpenCode v2.  
**Rust policy:** [project Rust guide](https://github.com/estyseesghosts/style-guides/blob/master/rust-style-guide.md), [Google Rust guide](https://google.github.io/styleguide/rust/), [Sandcat CODE-STYLE.md](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/CODE-STYLE.md) and [PROJECT-RULES.md](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/PROJECT-RULES.md).

## 0. Mission, boundaries, and definition of done

The objective is **not** to translate the TypeScript components into Rust one-to-one. The objective is a higher-quality, smoother Ratatui terminal client that matches or exceeds the behavior and information fidelity of original Margarita, using the stronger architecture and presentation lessons in the ZIP. In particular, the result must make tool execution, grouped activity, diffs, background shells, agent work, a running turn, prompt composition, model/context/cost, and the Ctrl+O transcript immediately understandable without visual noise.

**Non-negotiable interface contract**

1. **One main transcript, one multiline composer, one persistent single-row status footer.** No persistent conversation header, sidebar, decorative panel stack, or gratuitous box borders. An overview or dialog is a distinct route; a temporary status line or inline transient prompt is permitted when it has an actual purpose. The welcome panel is transcript-inline and scrolls away. This retains Margarita's original layout contract while applying the ZIP's more rigorous treatment of typography, fixed layout slots, and renderer performance.
2. **Compact shows outcomes; Detailed (`Ctrl+O`) exposes evidence.** The two modes share the same canonical conversation and semantic identities. A compact group must not erase a failed operation, an edit, a command, or useful agent prose. A detailed tool may reveal bounded data and an inspection action for the full retained source; it must not manufacture inaccessible output.
3. **Make working state legible.** Running work has a subtle animated glyph, verb and elapsed time attached to the current turn; ongoing shell/tool work is shown under its owning row. Finished work does not keep animating. Color never substitutes for a status word or symbol.
4. **Data fidelity is more important than animation.** All visible figures must be server-backed or explicitly labeled as estimates, unavailable, stale, display-clipped, or server-truncated. Do not invent a context percentage, elapsed duration, file line number, terminal exit status, model, cost or agent result.
5. **One source of behavior, separate renderers.** `core/` must build without Ratatui, GPUI, Silvestris or Makepad. `margarita/` must build without GPUI/Silvestris; Sandcat must build without Ratatui. When a change affects shared presentation, verify both consumers. Do not fix one client's display by corrupting the shared meaning for the other.
6. **Visual reference.** The visual reference is the TUI interface report (`01-ui-recreation-spec.md`, `02-ui-behaviour-and-interactions.md`), with these owner decisions applied: keep the four-segment orbit throbber (`◜ ◝ ◞ ◟`); no `▶▶` glyph in the footer; keep model and cost in the footer; keep the ASCII cat, the greetings and the verb list; supported platforms are Windows and Linux. Borrow layout, spacing, row glyphs and colour roles. Never copy another product's mascot, name, wording or brand colour values.
7. **The user's current scope is an interface-migration and parity pass.** Do not rebuild the OpenCode network stack, redesign Sandcat, adopt React/Ink, introduce a new UI framework, create another workspace, change service lifecycle, or add unrelated features. Repair shared behavior only where necessary for the promised UI contract.

### Required repository reading before any patch

Read and obey, in this order: `AGENTS.md`, `CODE-STYLE.md`, `PROJECT-RULES.md`, `docs/REPOSITORY-LAYOUT.md`, `core/docs/extraction-boundary.md`, `core/docs/client-core-api.md`, the project Rust guide, and applicable portions of Google's guide. **Note a stale document:** `docs/REPOSITORY-LAYOUT.md` still calls `margarita/` “reserved, no code”; the actual audited tree has a working standalone `margarita/Cargo.toml` and source files. Follow real workspace manifests and current source rather than the stale description, and repair the documentation in Task 01.

### Source notation

- **S:** [Sandcat / marg-rs tree](https://github.com/estyseesghosts/sandcat/tree/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f) — every path beginning `core/`, `margarita/`, `sandcat/` refers here.
- **T:** [Original Margarita tree](https://github.com/estyseesghosts/margarita/tree/fe212134632c198b65c69b723a318c6e42823b9b) — every `src/` or `docs/` path qualified “TS” refers here.
- **A01–A09:** the Markdown files numbered `01`–`09` in the attached `ui-interface-audits.zip`; section numbers and line ranges refer to those attached documents, **not** to the Sandcat tree.
- **G:** [project Rust style guide](https://github.com/estyseesghosts/style-guides/blob/master/rust-style-guide.md). Also follow [Google's canonical guide](https://google.github.io/styleguide/rust/). Section names are provided on every task.

### Shared release gate for **every** task

The implementer must provide **all** of these for each task: (a) a small scoped source diff, (b) a source-to-behavior mapping, (c) deterministic positive **and negative** tests, (d) an actual Ratatui `TestBackend` buffer snapshot and screenshots for UI changes, (e) a note on behavior in Compact and Detailed, (f) a before/after cost measurement if a paint/projection hot path changed, (g) exact verification output and known untested platforms, and (h) a narrowly scoped commit under the repository's required user Git identity. A task is **not** complete merely because it compiles or its text assertions pass.

Run from each affected workspace, not repository root:

```sh
cd core
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

cd ../margarita
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked

# If core changed, also verify the existing Sandcat workspace:
cd ../sandcat
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

If the `margarita/` workspace gains multiple packages, adjust its checks to `--workspace` consistently. A green Core test run **does not** prove the desktop or terminal consumer builds. Do not start or mutate the user's OpenCode service; use the repository's fake server for automated integration tests, with live tests only by explicit opt-in.

### Visual grammar to implement and consistently test

- **Layout:** transcript consumes remaining height; composer has two thin horizontal rules and one input region; footer has exactly one stable row. The queue strip, approval request and completions use reserved or overlaid transient space rather than repeatedly changing the composer height on small status updates. A multiline composer may grow to a documented cap (initial target: no more than one quarter of viewport height, minimum one text line); it scrolls internally after that.
- **Gutters:** user text `❯ `, assistant prose `● `, activity disclosure `▸` / `▾`, result continuation `  └` or `  ⎿`, failure `✗`, work-in-progress orbital `◜ ◝ ◞ ◟`. These are semantic, not decorative. Gutter columns must align even when a glyph falls back to ASCII. No line may occupy more display cells than its allotted rectangle.
- **Emphasis:** prose foreground; operation names and paths slightly stronger; statuses, timestamps, file metadata and omitted-row notices dim; success/warning/error colors only when they communicate status. Never paint entire rows bright red or green without a semantic reason. Source-code additions/deletions use subdued full-row backgrounds, not arbitrary-width text highlights.
- **Collapsed activity:** one summary line, at most one **current** live-work continuation, error continuations as necessary, and a count/inspection affordance. A single file edit remains individually visible; a batched edit group has a distinct aggregate change summary and per-file disclosures. A group containing 20 edits must not claim 20 visible inline diffs.
- **Expanded activity:** each underlying call is an individually focusable item; input, result, error, execution status and timing are discoverable with keyboard alone. Full data is accessible via bounded paging or Inspector, not by mounting megabytes of text at once.
- **No fake precision:** line numbers from real hunks when available; synthetic patches explicitly marked “snippet” or “approximate location.” Context percentage only when a matching model limit exists. Server-reported zero spend is `$0.00`; unknown is `—`, not zero.

**Size matrix to capture:** `40×12`, `60×18`, `80×24`, `100×30`, `120×35`, `160×48` terminal cells. Reproduce the two supplied problem screenshots as fixtures in addition to these standard sizes. Use a monospaced terminal for inspection; `TestBackend` cell assertions cover exact geometry, not visual taste. UI is subject to the repository instruction requiring user confirmation for new visual inventions: produce reviewable mock buffers/screenshots and obtain approval at milestone gates; do not silently substitute a newly invented visual language.

---

## Phase I — freeze behavior, make the shared presentation model correct

### Task 00 — Capture the baseline and build a reproducible parity corpus

**Dependencies:** none. **Files:** `margarita/src/transcript.rs`, `margarita/src/app/draw.rs`, `margarita/src/session_overview.rs`, `margarita/src/changes.rs`, `core/crates/presentation/src/transcript.rs`, `core/tools/fake-server/`, `core/tools/core-consumer/`; TS `src/ui/transcript-view.tsx`, `src/ui/composer-view.tsx`, `src/ui/overview-view.tsx`, `src/domain/transcript.ts`, `src/domain/footer.ts`. **Audit:** A02 §2–5, A03 §1–5, A05 §1–5, A06 §1–10, A08 §5. **Style:** G *When and how to write documentation*, *Use the right per-codebase test framework*, *Use context strings to clarify assertions*.

**Implement exactly:**

1. Record the Git SHA, manifest/lockfile versions and actual tree before modification. Write an inventory of all current Ratatui routes, controls and display models; identify which canonical data is available from `runtime`, which exists only in `projection`, and which is lost before `presentation`. Do not infer implementation from the stale directory-layout document.
2. Build deterministic fixture conversations with: 20 reads / five searches / one live call; read→edit→read; three edits including same-file repeated edits; successful and failed tool results; running/done/failed shell; nested `execute` with 100 children and a late failure; a child agent; interrupted work; actual and unavailable reasoning; large diff; huge minified JSON; 10,000 short messages; two servers with equal upstream session IDs; a moved project; stale/offline snapshots; usage before/after compaction; non-ASCII paths.
3. Maintain one **canonical fixture source** per case. Feed the TS reference where feasible and Rust fake-server/projection adapters separately, then record the semantic outputs and screenshot/cell-buffer goldens. If data formats differ, document the explicit mapping, never hand-edit the results to make them match.
4. Capture current `marg-rs` buffer snapshots at each target width, including both Ctrl+O modes, empty/busy composer, overview, changes panel, and pending form. Record specific bad layout behaviors rather than rating a screenshot subjectively. Build a regression ledger with `case`, `reference behavior`, `actual behavior`, `source`, `test`, and `severity`.

**Deliverables:** versioned fixture corpus and README under an appropriate `margarita/tests/` or shared fixture location; a buffer-capture helper using `ratatui::backend::TestBackend`; baseline screen captures; a defect ledger linked to task IDs below. No implementation changes beyond test infrastructure.

**Avoidables:** no “improved” UI before establishing evidence; no network calls in unit tests; no golden file regeneration without a reviewed source/semantic change; no assumptions that the attached ZIP describes OpenCode wire events.

**Regression traps and acceptance:** terminal size 40×12 must not panic; identical fixture bytes must always produce equivalent canonical outcomes; screenshots must be generated from current source, not static mock text; at least one failing **visual** test should reproduce an actual known mismatch before the migration begins.

### Task 01 — Lock down workspace boundaries and Rust review discipline

**Dependencies:** 00. **Files:** `AGENTS.md`, `CODE-STYLE.md`, `PROJECT-RULES.md`, `docs/REPOSITORY-LAYOUT.md`, `core/docs/extraction-boundary.md`, `core/Cargo.toml`, `margarita/Cargo.toml`, `sandcat/Cargo.toml`; TS `docs/03-system-architecture.md`, `docs/05-conversation-rendering.md`. **Audit:** A02 §1 (*render contract*), A07 §1 (*design system primitives*). **Style:** G *Code organization*, *Don't implement APIs in non-leaf modules*, *Prefer enum over bool in APIs*, *Traits: add implementations when necessary*, *Prefer borrows over deep copies*.

**Implement exactly:**

1. Correct the repository-layout documentation to acknowledge the existing standalone `margarita/` package and its independent lockfile. Preserve the core/sandcat/margarita no-cross-renderer dependency rules.
2. Add or extend **dependency graph assertions**: no `ratatui`/`crossterm` below `core/`; no `gpui`, `silvestris` or `makepad` transitively required to build `margarita/`; no `margarita` dependencies from `sandcat` or vice versa; no duplicated runtime-derived state in a frontend. Use existing independent-consumer checks rather than inventing a second rules engine.
3. Publish the only approved dataflow: `protocol-v2` → `conversations`/`runtime` → `projection` → `presentation` → frontend; `client-core` owns portable actions, target qualification, usage and UI-independent coordination. A frontend may retain local scroll offsets, focus, expansion viewport hints, and theme choice, never a competing authoritative server cache.
4. Create a small crosswalk of TS source and ZIP concepts to the chosen Rust modules. **Do not** copy the audited harness's React `Tool` object-hook system into Rust; start with typed data and ordinary match functions. Only define a trait if a real second implementation or testable polymorphism demands it.
5. Establish a change-review gate for new shared APIs: prove both Sandcat and marg-rs actually consume or need them; add direct contract tests in `core`; preserve `ServerId`, `SessionKey`, epochs and source IDs through all display actions.

**Deliverables:** updated architecture note, graph checks, source crosswalk and CI/test instructions for all three independent Cargo projects.

**Avoidables:** no giant common UI crate, no arbitrary microcrates, no `#[path]` inclusion from other workspaces, no renamed canonical identities for presentation convenience, no new OpenCode HTTP logic inside `margarita/`.

**Regression traps and acceptance:** run `cargo metadata` against each actual manifest and inspect dependency closure; Core and Sandcat still build separately; test a two-server same-ID fixture; old tests and CLI/noninteractive exports still pass. If a change needs more than a single shared interface, justify it with a concrete second consumer.

### Task 02 — Introduce a typed, renderer-neutral presentation contract

**Dependencies:** 00–01. **Files:** `core/crates/projection/src/model.rs`, `core/crates/projection/src/tools.rs`, `core/crates/presentation/src/transcript.rs`, `core/crates/projection/src/inspection.rs`, `margarita/src/transcript.rs`, `sandcat/apps/desktop/src/transcript_surface.rs`; TS `src/domain/transcript.ts` (node types and fold options), `src/domain/tool-children.ts`. **Audit:** A02 §§1–3 (*thin dispatcher/capability presentation*), A08 §2 (*message roles*). **Style:** G *Prefer enum over bool*, *Prefer named fields over tuples*, *Type names*, *Accept flexible references*, *Don't overuse type inference*; project rule: typed states and renderer-free Core.

**Implement exactly:**

1. Audit the current `PresentationRow`, `ActivityBurst`, `ToolChild`, `DiffPreview` and `TranscriptItem` fields. Write down which fields can faithfully encode a compact group, an individual detailed tool, a direct shell, a nested Code Mode child, an edit, and a delegation. Identify absent fields, particularly per-child visibility/owner, typed lifecycle state, source truncation, result availability, and elapsed/exit metadata. Make only the minimal required additions.
2. Establish named semantic display types or an enum for **content, tool group, tool detail, edit, shell, delegation, reasoning, lifecycle marker**, and a typed notion of `PresentationMode` (`Compact`/`Detailed`) if it simplifies call signatures. Do not use one `String` plus booleans to distinguish meanings. Existing `PresentationKind` may be extended in place; do not create parallel models.
3. Preserve `PresentationId` and `TranscriptItemId` mapping. Every visible group/child needs stable source ownership and a content revision. A group growing by one child must preserve its display identity; changing state or mode must not re-key unrelated prose. Source order is canonical order, never a sort by name, timestamp or category.
4. Keep metadata needed to inspect output even when inline display clips it. Define separate flags for **frontend display clipped**, **server truncated**, **full source fetch available** and **unknown**. Never infer server truncation from line-count budget.
5. Provide a pure presentation function that takes canonical items and mode and returns typed records with no Ratatui/GPUI styles, colors, pixel/cell rectangles, file IO or network calls. The frontend is allowed to choose appearance and viewport width; the backend determines semantic groups and what each individual operation means.
6. If replacing or changing a field, update the Sandcat consumer and its tests in the same bounded task. The existing Sandcat `render_detailed_activity_box()`, `render_detailed_read()`, `render_detailed_command()` and `render_detailed_edit()` are **useful real consumers**; do not break them to simplify Ratatui.

**Deliverables:** documented model invariants; pure projection tests for identity, mode, partial updates, failures, nested children, and reuse; adapters in both frontends; no frontend-specific imports in Core.

**Avoidables:** do not collapse all operations into a generic text blob; do not pass `serde_json::Value` straight into rendering; do not introduce a trait registry mimicking React; do not put ANSI, Ratatui `Style`, or theme colors into `presentation`.

**Regression traps and acceptance:** `ListPlan::Splice`/incremental revision tests continue passing; appending one tool does not recreate earlier messages; a failed or unknown tool remains renderable with its name and bounded safe output; clicks and inspection use the exact selected source ID on the exact owning server.

### Task 03 — Repair semantic activity grouping before drawing anything new

**Dependencies:** 02. **Files:** `core/crates/presentation/src/transcript.rs` (`build_rows_from`, `flush_burst`, `activity_burst`, `activity_box_row`), `core/crates/projection/src/tools.rs` (`classify`, `summarize_with`), `margarita/src/transcript.rs` (`routine_summary`, `group_lines`), `sandcat/apps/desktop/src/transcript_surface.rs`; TS `src/domain/transcript.ts` (`isFoldable`, `foldAssistant`, `mergeAdjacentGroups`, `summarizeTools`), `docs/05-conversation-rendering.md`. **Audit:** A02 §5 (*collapsed groups*), A02 §4 (*specialized tools*), A04 §6 (*nested agent progress*). **Style:** G *Prefer enum over bool*, *Pattern matching over check-then-unwrap*, *iterators versus direct loops*, *document invariants*.

**Implement exactly:**

1. Define the **group-boundary table** as tests before changing code. A user turn, actual assistant prose, compaction, session/agent/model switch, terminal failure, permission/approval boundary and separate delegation each closes an activity run. Hidden reasoning must **not** accidentally split an uninterrupted run. The same rule must work when events arrive one at a time.
2. Distinguish inspection/read/search/web work from edits, shells, Code Mode, and delegation. Adjacent low-salience investigation calls may aggregate; adjacent edits may aggregate **as an edit group**, but one edit must remain its own visible change. Failed operations must be named and their failure content discoverable without expanding unrelated routine work. Commands must never be described as file reads; unknown MCP calls retain their actual safe name and configured server identity when verified.
3. Fix `activity_burst()` losing completed `Search` and `Other` operations. Use the existing `projection::summarize_with()` counters or a consistent typed summary model; do not implement a second incompatible counting algorithm in `margarita/src/transcript.rs`. Preserve first-seen category order and truthful counts.
4. Replace the current `row_lines()` single `has_inline_diff` branch that swaps `group_lines()` for `diff_lines()` when **any** edit exists. A mixed group must be represented as category summaries plus separately targetable change evidence, not as a blob of all diff lines. A group with 100 edits may show one aggregate count and a small selected preview; the full group must remain navigable.
5. Explicitly render **one newest genuine running call** in a collapsed group, with name and safe first argument; only show a background-shell hint for the running shell that can be backgrounded. If nothing is running, do not leave a fake live line. Failures remain visible in source order and take priority over decorative status.
6. Do not deduplicate repeated edits into a fabricated “net diff” unless authoritative server change data supports it. The existing shared tests `repeated_edits_never_fabricate_a_net_diff()` and `a_mixed_group_partitions_reads_edits_and_failures_in_order()` become mandatory acceptance cases.

**Deliverables:** group-boundary policy tests, stable compact group records and renderer adaptation; screenshot comparisons for mixed read/edit/shell batches; a simple group grammar that handles 0/1/2/100 calls.

**Avoidables:** no grouping by elapsed-time guesses, no reordering by category, no tool disappearing when it is short, no expanded group by default just because an operation is running, no handling failures solely by changing text color.

**Regression traps and acceptance:** tests for `read→search→edit→read`, `read→failed bash→read`, `text→tool→text`, `tool→reasoning→tool`, `nested execute`, unknown MCP, stale and interrupted tools; no contradictory past/present-tense summaries, no count flicker, stable group ID after streaming append; a 100-child group has a bounded total visible height.

### Task 04 — Make Ctrl+O a real high-fidelity transcript mode

**Dependencies:** 02–03. **Files:** `core/crates/presentation/src/transcript.rs` (`build_rows_from`, mode, child presentation), `margarita/src/app.rs` (Ctrl+O, F3, projection), `margarita/src/transcript.rs` (render/group disclosures), `sandcat/apps/desktop/src/transcript_surface.rs`; TS `src/domain/transcript.ts` (`foldAssistant`, `reasoningVisible`), `src/ui/transcript-view.tsx` (`ToolDisclosure`, `ToolView`, `ExecutionMarkerView`), `docs/05-conversation-rendering.md`. **Audit:** A02 §§2–4, A05 §§1–5, A08 §§2–3. **Style:** G *Enums over bool*, *named fields*, *small leaf modules*, *explicit failure states*, *use tests with context*.

**Implement exactly:**

1. Make `Ctrl+O` switch **display projection**, not just a `detailed` boolean used for whitespace/cache keys. The current Rust `build_rows_from()` still collects non-delegate children into one routine row in both modes; this is the confirmed root of the superficial toggle. Choose one consistent model: either emit separately addressable detailed child rows, or emit a detailed activity container whose **every child** is addressable and expandable (as Sandcat already does). In either case, all calls must be inspectable individually.
2. Detailed rows expose status, full safe tool name and meaningful arguments, timing where source-backed, result summary, errors, truncation, and a stable disclosure target. Implement per-tool preview and Inspector selection; make command and edit detail renderers distinct. Reasoning text appears only if the provider actually supplied it; if tokens exist but text does not, display an explicit unavailable state, not fictional text.
3. Compact and Detailed share the same source message order; no assistant prose is suppressed, even a single short message between operations. A completed turn gets a static completion marker, not a restarted running animation. Preserve interruptions and compaction notices.
4. Group/child disclosure is **independent** of global mode. A user may open one compact group, then one child inside it, without turning on Detailed. Returning from Detailed must restore the previous per-group and per-child choices; it must not erase the draft.
5. Render-time previews are bounded by **physical rows** after Unicode width, margins and gutter, not only by source line count or UTF-8 byte length. Define defaults (initial targets: compact routine child 3–8 rows, detailed ordinary tool 20–48, expanded tool up to 100; exact budgets configurable and documented); always report omitted rows and an actual inspection action.
6. Keep the mode toggle under the existing keyboard precedence. A modal/permission/completion must not be bypassed by Ctrl+O; avoid accidental text insertion. Display `Compact`/`Detailed` in an unobtrusive transient confirmation only when needed, not as a permanent new toolbar.

**Deliverables:** stable detailed semantic presentation, keyboard/mouse disclosure, mode-aware preview budgets, active/finished lifecycle rows; parity snapshots from identical canonical fixtures in both modes; deterministic tests of no lost prose, reasoning absence, errors and tool inspection.

**Avoidables:** do not simply set `expanded=true` on one huge activity blob; do not show raw JSON for all tools; do not fetch megabytes before opening a view; do not make Detailed a separate scrolling route or a mode that changes server data.

**Regression traps and acceptance:** Ctrl+O on a turn with 20 tool children yields 20 individually reachable tool results; each tool may expand without unrelated expansions; a 1MB output remains bounded; an arriving tool updates its own presentation without recreating historical rows; no HTML/ANSI injection or lost data; read position survives the toggle (Task 05).

### Task 05 — Preserve the reader's exact logical position through modes and mutations

**Dependencies:** 02–04. **Files:** `margarita/src/transcript.rs` (`Anchor`, `restore_anchor`, `render_anchor`, `scroll`, `toggle_at`), `core/crates/presentation/src/transcript.rs` (`PresentationId`, `ListPlan`), `core/crates/projection/src/viewport.rs`, `margarita/src/app.rs`; TS `src/ui/transcript-view.tsx` (`captureCrossModeAnchor`, `captureHistoryAnchor`, `toggleDetails`), `src/domain/sticky-prompt.ts`, `docs/05-conversation-rendering.md`. **Audit:** A08 §5 (*height cache, offsets, virtual scroll*), A01 §1 (*offscreen work*). **Style:** G *Ownership/borrowing*, *Prefer named fields*, *avoid deep copies*, *performance comments explain cost*.

**Implement exactly:**

1. Represent a reading anchor as a **stable semantic item/part ID plus an offset within the displayed row**. Preserve a source-ID fallback across Compact/Detailed when a group row is replaced by child rows. The current `Anchor` includes `PresentationId`, `source`, and `byte_offset`; extend/adapt its restoration logic, rather than replacing it with a raw terminal row index.
2. Separate explicit `FollowTail` from `ReadingHistory`. Only a user who is actually following the bottom gets auto-follow on new output. Scrolling up, expanding a historical tool, searching, paging, or opening a diff must not silently reset to bottom. Returning to tail is an explicit action (`Ctrl+End` or an indicated follow control).
3. On `PageUp` at the earliest rendered history row, load or expose older content while keeping the previously visible first semantic row at the **same screen position** after the page resolves. Preserve the anchor while an asynchronous page request is pending; ignore stale requests after session/epoch changes.
4. On Ctrl+O or resize, prefer an on-screen stable user/assistant-text anchor; otherwise resolve to the nearest surviving canonical tool/turn boundary. Do not snap the reader to the last message just because one exact presentation ID no longer exists.
5. Use a persistent, width-sensitive layout/height cache keyed by row identity, revision, mode, expansion and width. Width changes invalidate computed line breaks but **not** semantic selection/identity. Ensure mouse hit maps update with the last painted buffer.
6. Add a low-noise sticky prompt strip only when an earlier user prompt scrolled out during history reading; do not show it while following the live tail. Borrow the original `stickyPrompt()` semantics and ZIP's measured-height/anchor concepts; avoid copying the ZIP's React overscan implementation into Ratatui.

**Deliverables:** anchor unit tests, viewport scenario fixtures, stable hit-test tests and terminal screenshots showing the same on-screen prose before/after Ctrl+O, resize, older-page prepend, expansion and background output.

**Avoidables:** no `scrollTop`-only persistence, no full replay of 10,000 rows per keypress, no forced scroll to bottom after a token event, no raw byte offset interpreted as Unicode cell offset without a mapping.

**Regression traps and acceptance:** `PageUp→older history`, `Ctrl+O→Ctrl+O`, `resize 120→60→120`, `expand old diff`, `background session activity`, `source deletion`, `two-server switch`; each retains a sensible semantic anchor, the correct selected session, and the untouched composer draft.

---
## Phase II — tool, diff, shell and agent surfaces

### Task 06 — Replace generic tool strings with explicit tool presenters

**Dependencies:** 02–04. **Files:** `core/crates/projection/src/tools.rs` (`classify`, `label`, `build_child`, `presentation`), `core/crates/projection/src/inspection.rs`, `core/crates/presentation/src/transcript.rs`, `margarita/src/transcript.rs` (split `group_lines` and child rendering into concern-specific leaf modules), `sandcat/apps/desktop/src/transcript_surface.rs`; TS `src/ui/transcript-view.tsx` (`ToolDisclosure`, `ToolView`), `src/domain/transcript.ts` (`describeTool`, `semanticPreview`), `src/domain/tool-classification.ts`. **Audit:** A02 §§1–4 (render contract, status dispatcher, specialized per-tool UIs), A03 §1 (command-first shells). **Style:** G *Name leaf modules after the primary item*, *Don't implement APIs in non-leaf modules*, *Pattern matching*, *Add traits only when necessary*, *Avoid abbreviations*.

**Implement exactly:**

1. Define a narrow **tool-display classification** with variants for `Read`, `Search`, `Web`, `Edit/Write/Patch`, `Shell`, `Code/Execute`, `Delegate`, `MCP`, and `Unknown`. Keep original tool name and qualified identity on every record. Do not infer a tool's category only from output prose. Unknowns must remain visible.
2. Write a reusable pure formatting policy **per category**, not one all-purpose `format!("Tool {body}")`. Read shows useful path/range; search shows pattern, target, grounded result count if supplied; web shows URL/query; write/edit shows path and grounded addition/deletion counts; shell shows command/status; code/execute shows nested operation count; delegation shows task/agent and progress. If a count cannot be verified, omit it.
3. Introduce a small terminal-only renderer dispatcher in `margarita/src/transcript/` with leaf files chosen by clear reason-to-change, e.g. `tool_row.rs`, `tool_result.rs`, `diff_view.rs`, `shell_view.rs`, `activity.rs` (final names justified by contents). Use typed `match` on category/state. Implement the ZIP's **thin dispatcher + specialist view** principle, not its massive object-hook API or build-time React plugin system.
4. Show use-state and result-state consistently. A queued call, pending permission, running call, completed call, rejected call, canceled/interrupted call and failed call are distinct. Header appears immediately with **partial parameters**; unreported input must be blank/“pending”, not silently replaced by stale data. A resolved error must not look like success.
5. Keep collapsed success quiet: one strong operation label and at most a dim one-line result. Running/failed work may expose bounded progress/error lines automatically. An individual expanded result can reveal a larger preview and inspection action. Do not force the user to expand an error to learn the reason.
6. Add reliable `copy exact tool input`, `copy result`, `copy error` actions through existing canonical inspection/copy pathways. Visible preview and raw copy are different representations: copy must not return display-clipped strings, and failed inspection must say why it is unavailable.
7. Make the header/result layout explicit at terminal-cell level: one status column, one disclosure column when applicable, one text content column, hanging indents for continuation; no double `└` when a nested result already has a gutter. Use cell-aware truncation (`unicode-width`/graphemes) and clip at the row boundary.

**Deliverables:** independently testable formatter units, typed status mapping, category-specific Ratatui renderers, root dispatcher, small shared-model changes only if required, and the same behavior in Sandcat when shared records change.

**Avoidables:** no giant `match` in `draw.rs` or 1,500-line transcript renderer; no extracting a tool status from English error strings (the ZIP flags this as brittle); no ANSI passthrough to Ratatui; no `unwrap()` on malformed JSON; no new traits/macros for a fixed finite set of tool types.

**Regression traps and acceptance:** same canonical tool played through queued→running→complete and queued→permission→rejected must retain ID and a stable row; unknown MCP functions show sanitized names; invalid/missing tool params do not panic or vanish; result inspection uses correct session/host/epoch; text stays aligned at widths 40/80/120.

### Task 07 — Give Code Mode nested operations a real physical-row budget and navigation

**Dependencies:** 02, 04, 06. **Files:** `core/crates/presentation/src/transcript.rs`, `core/crates/projection/src/tools.rs` (`ToolChild`), `core/crates/projection/src/inspection.rs`, `margarita/src/transcript.rs`, `margarita/src/app.rs`; TS `src/domain/tool-children.ts` (`toolChildBudget`, `pagedToolChildren`), `src/ui/transcript-view.tsx` (child paging and disclosure), `src/domain/transcript.ts` (`summaryEntries`). **Audit:** A02 §§3–5 (nested calls/grouped tools), A08 §5 (*bounded window*). **Style:** G *Use explicit types*, *Prefer borrows*, *keep cost explicit*, *Test module and documented invariants*.

**Implement exactly:**

1. `execute`/Code Mode is a container with its **own ordered child list**, not a single opaque script success/failure row. Each child's real name, status and available input/output/error must be independently visible. The original Margarita's `summaryEntries()` counts the underlying children in summaries; match that instead of reporting only “Ran one code script” when 40 operations ran.
2. Compute a **single aggregate child-display budget in actual painted rows**, including label rows, wrapped errors/output, omission notices and footer. Do not budget each child independently and then render 100 × 12 rows. Suggested initial minimum: show several child names plus the most relevant failure and active call in a 24-row terminal, with a stable `showing N of M · page P/Q` footer.
3. Order children canonically. Display status for *every* reachable child; prioritize rendering useful failure context in the currently visible page without silently dropping other child identities. Page with the original's `[`/`]` focused-child bindings when composer is empty; keep brackets as literal text when editing a draft.
4. For huge nested trees, load only the selected page's preview and make the rest inspectable on demand. Store child-page selection by source ID and session, reset or clamp it on actual source deletion/epoch change, not on every stream delta.
5. Do not attribute a nested MCP call to a named server unless the **owning server's catalog** verified that namespace. Use an “external tool” classification otherwise; preserve its actual call name for inspection.

**Deliverables:** shared child paging model and tests, compact/detailed nested presenters, keyboard focus/page controls, false/real truncation indicators and negative tests for missing/failing children.

**Avoidables:** no flat concatenated text of 100 tools; no fake status transitions; no stale child details after route change; no O(children × loaded-history) scanning during animation; no extra interactive pane if inline paging suffices.

**Regression traps and acceptance:** 100-child execute with failures at indexes 1, 40 and 99; each ID reachable exactly once in ordered pagination; narrow widths count wrapped physical rows; changing parent tool output preserves page and focus where possible; no nested response gutters duplicated.

### Task 08 — Repair the shared diff model before rewriting its painter

**Dependencies:** 02–03. **Files:** `core/crates/projection/src/tools.rs` (`edit_diff`, `parse_patch`, `DiffLine`, `DiffPreview`), `core/crates/protocol-v2/src/diff.rs`, `core/crates/runtime/src/diff_cache.rs`, `core/crates/client-core/src/diff_review.rs`, `core/crates/presentation/src/transcript.rs`; TS `src/domain/edit-diff.ts`, `src/domain/diff.ts`, `src/ui/overlays.tsx`. **Audit:** A05 §§1–3, §6–8 (*structured diff, source/fallback, size limits, context reconstruction*). **Style:** G *Prefer named fields*, *Enums for state*, *Error reporting*, *Avoid deep copies*, *small pure parsers*.

**Implement exactly:**

1. Preserve the existing verified precedence: **server-supplied patch → input `patchText` → conservative synthesized old/new or write-content patch**. A synthetic patch must be explicitly marked as an **input-relative snippet**, not a whole-file diff with factual file offsets. Do not read the user's filesystem by default to fill missing server evidence; the ZIP's contextual file-scanning approach is a separate optional feature with distinct permissions, and is **out of scope** for this pass.
2. Upgrade or validate the model so a diff can express file path, old/new display line numbers where real hunk headers supply them, hunk boundaries, add/remove/context/header/meta roles, aggregate counts, server-truncated indicator, display-clipped indicator, binary/no-diff/unavailable states, and a pointer or request key for full inspection. Parsing errors must retain safe fallback text.
3. Count additions/deletions without counting `+++`/`---` header lines. Handle hunk headers with zero-length sides, CRLF, missing terminal newline, multiple hunks, escaped filenames, `/dev/null`, renamed files and empty patches. Test the semantics of `\ No newline at end of file` metadata explicitly.
4. Retain source provenance when `DIFF_LINES = 400` truncates `projection::DiffPreview`: the parser can bound inline evidence, but must never present the 400 lines as the complete patch. Differentiate `server provided incomplete patch`, `front-end preview clipped`, and `full source unavailable` on screen and in the inspection action.
5. Make parse/normalize work **once per content revision**, not once per visible line or frame. Cache only bounded structured previews by canonical tool/change ID plus source revision; do not store multiple mutable competing diff caches. `runtime::diff_cache` stays authoritative for server diff responses; frontends cache only layout/highlighting derived from them.
6. Introduce a cheap, correct parser fallback for unexpected diff syntax. Never drop the original patch text merely because a syntax-coloring attempt fails. Preserve truthful totals even if a viewport shows 10 of 400 retained rows.

**Deliverables:** typed hunk/line structures or a documented extension of the current types, stable source-vs-synthetic provenance, pure parser tests including adversarial cases, unchanged diff request ownership/cancellation in `DiffReview`, and consumer updates where needed.

**Avoidables:** no file reads to fabricate line numbers; no arbitrary normalization that silently changes user code; no `String`-matching on displayed error text for control flow; no passing a partially cropped patch back into a unified-diff parser; no unbounded per-file cache.

**Regression traps and acceptance:** real Git patch + synthesized write + same-file repeated edits; correct counts and line-number sequence; binary and missing patches clearly labeled; not one diff is lost because highlighting is disabled; late diff responses rejected after session or request changes.

### Task 09 — Implement one professional structured Ratatui diff renderer

**Dependencies:** 02, 08. **Files:** new focused `margarita/src/transcript/diff_view.rs` (or similarly named), `margarita/src/transcript.rs` (`diff_lines`, `append_diff`, `diff_line_style`), `margarita/src/transcript/markdown.rs`, `margarita/src/changes.rs`, shared `DiffPreview`; TS `src/ui/transcript-view.tsx` (`<diff>`), `src/domain/edit-diff.ts`, `src/ui/theme.ts`. **Audit:** A05 §§1–5 (*structured line/gutter pipeline, color engine, fallback, highlighted code, browser*) and §“Notable findings” (do **not** repeat its width and line-number inconsistencies). **Style:** G *Small leaf modules*, *Borrowing over copies*, *const functions responsibly*, *No unsafe*, *Use tests with assertions that say what failed*.

**Implement exactly:**

1. Design a **two-column cell geometry** from the actual `Rect`: left gutter holds source line numbers, `+`/`−`/space marker and a separator; the right content region holds code. Compute digit width from the highest actual line number in the visible hunk; never assume a fixed 80-column terminal. At 40 columns, deliberately degrade by omitting line numbers before losing the operation marker and code content. Never use `max(1, width - gutter)` in a way that paints outside the rectangle.
2. Render each diff line from semantic roles; source line numbers increment according to the unified hunk semantics. Context lines have both sides when useful; removed lines consume old numbering; added lines consume new numbering. Synthetic snippets explicitly show `?`/“snippet” instead of pretending to know full-file offsets. Hunk headers and omitted lines use muted text.
3. Use subdued full-row addition/deletion backgrounds, starting from the original Margarita dark tokens `addedBg=#1f3a26`, `removedBg=#46232a`, with readable foreground text. Paint the **entire allocated row rectangle** (`Buffer::set_style` or equivalent safe Ratatui buffer operation) before painting code spans. The current span-only implementation makes colored strips stop abruptly at the end of text: this must be repaired.
4. Add language-aware syntax coloring for common project languages **after** the geometry is correct (at least Rust, TypeScript/JS, C/C++, Python, JSON, Markdown, shell, YAML). Language detection is from authoritative path/type, not guessed from arbitrary source content. Highlighting is optional: the fallback still shows correct numbered and colored diff lines. Use a small bounded highlighter with an owned dependency and clear license; do not embed a browser renderer or paste the ZIP's proprietary `color-diff` engine.
5. Keep diff lines on one physical row by default, **clip horizontally at the code-column boundary** and offer a separately documented horizontal-scroll or inspect control for full long lines. Never run diff content through the prose `wrap_text()` word wrapper. Ellipsis is presentation only; exact line text survives canonical storage and copy.
6. Add optional **word-level changed-segment emphasis** only after line-level rendering, real line numbers and fallback mode work. If implemented, keep one algorithm and one test suite; the ZIP explicitly identifies diverging word-diff algorithms as a bug. Word emphasis must not erase line-level add/remove meaning or make low-contrast text.
7. Bounded previews: a quiet successful small edit may show a few changed lines; compact preview initial ceiling 8–12 physical lines per selected edit, Detailed 32–64, an explicitly expanded preview at most 100. A multi-edit group has a **total** inline budget; no unbounded wall of red/green. Show `… N more lines · Enter inspect` when clipped. Failures get explanation ahead of patch evidence.
8. Cache layout and highlighting using `(source ID, content revision, width, mode, theme revision, display limit)` with a clear memory bound. On resize, recompute geometry and never reuse 120-column ANSI fragments at 40 columns. Paint only the visible portion; do not convert thousands of diff lines into `Line<'static>` every spinner tick.

**Visual target (illustrative geometry, not a hard-coded width):**

```text
● Updated src/file.rs  +18 −7
    42 │  fn parse(input: &str) {
    43 │ −    old_call();
    43 │ +    new_call()?;
    44 │  }
       … 13 more lines · Enter inspect
```

Added and removed rows above would use **quiet**, full-content-width backgrounds rather than bright solid blocks. All gutters and captions are dimmer than code. At 40 columns, line numbers can disappear; code, marker and omission state cannot.

**Deliverables:** `TestBackend` geometry snapshots at 40/60/80/120/160 columns; syntax-highlight-on/off goldens; role-specific palette tests; pure layout tests for tabs, Unicode, 10,000-character line, trailing newline and malformed hunk; integrated inline diffs in tool detail.

**Avoidables:** do not style one giant string with generic prose wrapping; no hardcoded saturated green/red; no blank extra panel to “solve” clipping; no inaccurate line numbers; no duplicate independent highlighter/parser paths; no stale buffer colors after collapse/resize.

**Regression traps and acceptance:** two provided screenshot-like fixtures no longer create a wall of filled red/green text; full-row background reaches exactly the allocated right edge and no farther; code never occupies gutter cells; `NO_COLOR` retains markers and text; long-line copy returns source text; repeated width changes do not leak old highlights or grow cache unboundedly.

### Task 10 — Repair the dedicated Changes / `/diff` reviewer and reuse the same renderer

**Dependencies:** 08–09. **Files:** `margarita/src/changes.rs` (`render_file_list`, `render_patch`, `patch_line`, `hunk_offset`), `margarita/src/app/draw.rs` (changes split), `margarita/src/app/operations.rs`, `core/crates/client-core/src/diff_review.rs`, `core/crates/runtime/src/diff_cache.rs`; TS `src/ui/overlays.tsx` (`DiffDialog`), `src/domain/diff.ts`. **Audit:** A05 §§5–7 and §“Notable findings” (*scope, file list, offset and large/binary states*). **Style:** G *Explicit state and error types*, *Borrowed reads*, *Do not overuse type inference*, *single source of parsing truth*.

**Implement exactly:**

1. Reuse Task 09's diff-cell engine for **both** inline tool diffs and the full Changes reviewer. Remove `changes.rs::patch_line()`'s separate simplistic color parser. The server's `FileDiff` remains authoritative for actual session/turn changes; never replace it with tool-input guesses.
2. Preserve the existing request identity and race guard in `DiffReview`/`DiffTicket`; do not let a late diff from old session A replace session B's view. Keep file selection and hunk offset stable when refreshed data is logically the same and clamp them on actual file count/length changes.
3. Provide a usable file-list/patch layout: at wide widths, a narrow file column and wide code column; below a measured threshold, stack the list above the diff or show a single-pane file/detail navigation. The existing `width<72` stacking and `area.width>=112` outer split interact; test all breakpoint combinations so no 1–5-cell code region is accidentally shown.
4. In file list: show status marker, safely clipped filename preserving meaningful basename, `+N −M` separately colored but not overbearing, selection and position. In detail: filename, patch scope (latest turn vs selected range vs session), line/hunk position, actual server-truncation/binary/unavailable notice, and navigation instructions. Always show the selected file even when there are more than a viewport of files.
5. Correct scrolled patch height and offset when terminal resize, notice rows or changing files alter the body size. Separate **logical hunk position** from **painted physical row** if syntax/width formatting changes. `PageUp`/`PageDown` must move predictably and never skip/hide the final lines.
6. Build mouse and keyboard navigation from the same typed selection/focus commands; preserve current conversation draft and scroll anchor when closing Changes. The Changes view should not silently steal focus on every background update.

**Deliverables:** one shared Ratatui diff renderer used by inline and Changes; tests for wide/narrow split, empty/large/binary/missing patch, late diff response, file navigation, resizing and UTF-8 names; before/after screenshot pairs.

**Avoidables:** no second independent patch parser, no forcing a split at 40 columns, no file reads to “fix” unavailable server patches, no fabricated diff results after a revert or move, no full array reformat at every scroll key.

**Regression traps and acceptance:** opening/closing Changes never changes draft text or transcript anchor; a 1,000-file result remains navigable in bounded memory; position `N of M` remains accurate on resize and page navigation; all widths keep a nonzero useful code region; server `more`/truncated state remains visible.

### Task 11 — Give shells a professional live/final lifecycle instead of a three-line generic tail

**Dependencies:** 02, 04, 06. **Files:** `core/crates/runtime/src/supervisor/shells.rs`, `core/crates/runtime/src/supervisor/shell.rs`, `core/crates/runtime/src/snapshot.rs` (`ShellOutputView`), `core/crates/presentation/src/transcript.rs` (`shell_row`, `shell_tail_lines`), `margarita/src/transcript.rs` (`shell_lines`, `SHELL_TAIL_LINES`), `margarita/src/jobs.rs`; TS `src/ui/transcript-view.tsx` (`shell`), `src/domain/transcript.ts` (`boundedPreview`/`boundedTailPreview`, background hint), `src/domain/shell-job.ts`. **Audit:** A03 §§1–6 (*two-phase shell design, last-five live tail, final preview, timings, jobs*), A02 §4 (*shell tool specialization*). **Style:** G *Error reporting*, *Borrowing*, *small leaf modules*, *no async under a lock*; project rules: server-qualified shell identity and bounded output.

**Implement exactly:**

1. Establish typed lifecycle: pending/queued, permission-waiting, running, waiting-for-output, completed with known exit code, failed, timed-out, interrupted/canceled, and stale/unknown. Do not collapse all terminal states into `done` or `failed`. When the backend doesn't supply an exit code, omit it. A command's display never claims completion while the server still reports it running.
2. **Live phase:** paint command first, then a stable status row with elapsed time from verified start when available, plus a compact **newest five visible lines** preview (initial target, tunable). Show output line count/byte size only if available or explicitly labeled as an estimate. Keep the current incomplete last line visible or show a pending-line indicator when safe; do not silently hide live progress because it lacks a trailing newline.
3. **Completed phase:** show status/exit code/duration where authoritative, followed by a few useful result lines and `… N lines hidden · Ctrl+O/inspect` when there is more. Detailed/expanded mode raises the bounded preview (e.g. 20–60 physical rows). Preserve exact full source for Inspector or an on-demand server fetch when available; do not equate the existing 8KiB watched tail with full historical stdout.
4. Separate final **stderr/warnings** when wire data supports it; do not fabricate stderr by coloring anything containing the word “error”. A failing command should display its actionable tail without user expansion. Keep Bash/PowerShell text and path semantics correct on Windows; distinguish server shell output from the user's own terminal shell.
5. Use one consistent shell display pipeline whether the shell is an ordinary canonical `ItemKind::Shell`, a `bash`/`shell` tool child, or a background job entry. Share semantic status and preview logic; each frontend chooses its own drawing. Never run an untrusted terminal emulator in a preview.
6. Sanitize terminal control sequences safely. The existing `sanitize_shell_text()` strips CSI/OSC sequences, which is a valid secure baseline. Optional **safe SGR-only** highlighting may be added for finished output if implemented with strict parsing and a plain fallback; deny cursor movement, OSC 8/52, DCS, terminal title and other side-effecting escapes. Never pipe arbitrary server text to the terminal directly.
7. Background hint must be attached to **that exact running shell** only after the real duration threshold (the TS reference uses ten seconds); it must not follow an unrelated tool appended later. Show actual backend-supported background action, not a fake key hint. Job refresh errors must label retained data as stale.
8. Keep shell watchers bounded and scoped to the owning server and qualified session. Respect `SHELL_TAIL_BYTES`, `MAX_WATCHED_SHELLS` and polling controls in `runtime::supervisor::shells`; do not increase these to achieve richer inline UI. Rich display comes from inspecting retained/available source, not exponentially larger polling.

**Deliverables:** typed shell lifecycle display record, live/final Ratatui renderer, integrated job detail, safe sanitizer tests, mode-specific bounded preview and exit/timing fixtures; source/copy completeness story documented.

**Avoidables:** no unconditional three-line limit in Detailed, no 1000-line uncontrolled output in Compact, no direct `\x1b` execution, no progress redraw that invalidates entire history, no off-by-one on incomplete last lines, no “running” status retained after confirmed completion.

**Regression traps and acceptance:** >10,000 streamed lines; no output yet; long single line; mixed CRLF; ANSI/OSC escape attacks; runtime truncated; shell dies while client offline; an unconfirmed timed-out shell; Powershell Windows path and `$` commands; output in session A does not appear in B; painting stays bounded and no shell watch leaks on navigation.

---
## Phase III — live activity, footer, composer, navigation, dialogs

### Task 12 — Render subagents, background jobs and delegated tasks as actual work

**Dependencies:** 02–04, 06–07, 11. **Files:** `core/crates/presentation/src/transcript.rs` (`ToolCategory::Delegate` handling), `core/crates/client-core/src/active_family.rs`, `core/crates/runtime/src/snapshot.rs` (`ChildThread`, `JobsState`), `margarita/src/jobs.rs`, `margarita/src/transcript.rs`, `margarita/src/app.rs`; TS `src/domain/worker.ts`, `src/ui/transcript-view.tsx` (`worker` node), original job-state docs. **Audit:** A04 §§1–10 (*inline agent tree, task statuses, footer/task dialogs, recent activity*), A02 §4 (*AgentTool*). **Style:** G *Enum states*, *named fields*, *error reporting*, *small components by responsibility*, *test missing/unknown cases*.

**Implement exactly:**

1. Make delegation a **long-lived semantic operation** rather than a completed “ran another tool” line. Show the delegated agent/task name, real status (queued/running/waiting/completed/failed/canceled/unknown), activity summary, and a `child session`/job inspection affordance when server metadata provides one.
2. Borrow A04's **multi-surface information model** but not its five independent caches: one authoritative `runtime`/`client-core` job model feeds inline transcript, compact background-job status near the prompt/footer if useful, and `/jobs` detail. Distinguish server-confirmed running child from stale last-known activity. Link child sessions by qualified `SessionKey` and real ancestry, not a title/string heuristic.
3. Parallel agent tasks can display a restrained tree: parent row and indented immediate children; only claim deeper hierarchy when source ancestry supports it. Cap visible children to a few lines with `N more · inspect` and a paged list. Use static box-drawing lines; do not animate every teammate independently.
4. Running child should show its actual latest tool category or progress where available; if only a start/finish flag exists, show that instead of inventing “searching files.” Completed child retains a useful result summary and duration if verified. Failures stay visible, including the specific child that failed and why when source reports it.
5. Reuse existing `/jobs` status semantics, job selection and output views. It is already careful about retained stale rows and qualified shell output—preserve those tests. Offer a keyboard route to a child's session without changing parent session or abandoning the unsent draft; retain parent return navigation.
6. Background stop, permission and form actions must target the exact child/server/epoch. A stale selected job must fail closed. No UI element should imply that leaving a session stops the underlying execution.

**Deliverables:** typed delegation presenter, stable bounded child-tree layout, consistent job status displays and tests, navigation and stale ownership fixtures, screenshots for one/three/100 children.

**Avoidables:** no fake nested hierarchy, no bright badge per child, no network polling from Ratatui widgets, no user-visible stop control for non-stoppable finished work, no separate local job truth.

**Regression traps and acceptance:** child A and B can share upstream IDs on separate servers; stop action affects only exact selected running job; parent/child roundtrip retains drafts and anchors; child statuses update without full transcript repaint; stale/offline job metadata never reads as live.

### Task 13 — Replace the simple spinner with a transcript-inline animation system

**Dependencies:** 02, 04–05. **Files:** `margarita/src/app.rs` (`SPINNER_FRAME_MS`, `activity_redraw`, `activity_started`), `margarita/src/app/draw.rs` (`activity_label`, `spinner_glyph`), `margarita/src/transcript.rs` (turn marker), `core/crates/presentation/src/transcript.rs`; TS `src/domain/throbber.ts`, `src/ui/throbber-view.tsx`, `src/ui/transcript-view.tsx` (`ExecutionMarkerView`), `src/i18n/en_us/throbber.ts`, `docs/21-throbber.md`. **Audit:** A01 §§1–5 (*single shared visible clock, leaf animation row, glimmer/shimmer, reduced motion*), A09 §§1, 4 (*fixed status slots and not repainting logo/history*). **Style:** G *Documentation of invariants*, *explicit lifecycle and ownership*, *do not introduce global mutable timing state*, *avoid pointless `Arc`/copies*.

**Implement exactly:**

1. **Move the running-turn indicator into the transcript.** It belongs immediately after the latest assistant/tool output of its owning turn, not in the global notice slot directly above composer. Each turn marker is a typed semantic presentation row; when the turn finishes it becomes a static completion/interruption/failure marker. The notice strip remains for notices.
2. Port Margarita's **signature four-frame orbit** (`◜ ◝ ◞ ◟`, 150 ms cadence) and a graceful ASCII/static fallback. Add the original's state-sensitive label, e.g. “Investigating…”, “Editing…”, “Running tests…” only when evidence supports the category; otherwise use a noncommittal decorative verb. Labels must remain stable through short status fluctuations, with optional slow rotation every few minutes, not every tick.
3. Implement a **subtle color glimmer across the displayed verb's graphemes**, retaining fixed text width and a stationary dim byline. Approximate original shimmer period (~1.8 seconds) or adapt the ZIP's smoother per-character animation, but derive frames purely from `(monotonic elapsed, semantic state, theme)`; no cumulative mutable ANSI strings or randomized per-frame content. Keep text legible without animation.
4. Show formatted **wall-clock duration** (`42s`, `3m 12s`, `1h 4m`) using a trustworthy server timestamp/start where present; if duration begins at local observation because source time is unavailable, label or omit unsupported precision. Show `↓ N tokens` only for actual reported output usage, not an estimate derived from character count. Finished marker displays source completion time when available; don't reset timer on reconnect/resume.
5. Build a **single redraw scheduler** using the existing Tokio event loop, not one timer per component. Animation tick subscriptions are only active for a visible running turn, focused/visible terminal where appropriate, and when reduced motion is off. A cheap clock callback should update at most the relevant terminal cells/row content; all expensive projection/layout remains cached. On hidden historical turns no animation work is needed.
6. Make reduced motion and ASCII/no-color behavior **live toggles**; do not read the setting once at mount and leave a timer running. Respect foreground/background focus. Optional tips appear rarely, only for actual available keybindings, and must not change composer height unpredictably.
7. Keep status/tip geometry stable. A row may switch from animated text to static summary without leaving duplicate rows or moving the cursor. If terminal width is too narrow, drop token metadata, then duration, then decorative verb, leaving a meaningful status glyph/text.

**Deliverables:** small pure animation math module; terminal color blending/clip utilities; single activity row painter; lifecycle tests with a fake monotonic clock; reduced-motion/visibility tests; screenshot or short captured animation evidence without borrowing copyrighted visuals.

**Avoidables:** don't run a 16ms full Ratatui draw for every animation subscriber merely because A01's Ink clock uses 16ms; don't render “Running 192s” in the composer notice strip; don't animate finished turns; don't invent token counts; don't copy the audit's red-stall/fps rainbow effects without a specific use case.

**Regression traps and acceptance:** offscreen running turn causes no animation-driven layout work; reconnect doesn't restart its duration; run→complete and run→fail end animation cleanly; 40 columns stay within width; choosing reduced motion at runtime stops the tick; no cursor blinking/flicker during active diff or input typing.

### Task 14 — Restore and improve footer parity using existing Core usage data

**Dependencies:** 01–02. **Files:** `margarita/src/app/draw.rs` (`render_footer`), `margarita/src/app.rs` (selection/actions), `core/crates/client-core/src/usage.rs`, `core/crates/projection/src/usage.rs` (`UsageSnapshot`, `Context`), `core/crates/runtime/src/snapshot.rs` (`SessionSummary`), `margarita/src/catalog.rs`, `margarita/src/app/queue.rs`; TS `src/domain/footer.ts`, `src/ui/composer-view.tsx` (`Footer`), `src/domain/usage-analytics.ts`, `docs/13-usage-footer.md`. **Audit:** A06 §§1, 6–8 (*prompt/status mode*), A09 §§1, 4–5 (*status lines, context visualization, notifications*). **Style:** G *Named fields and typed data*, *explicit error/unknown states*, *small pure functions*, *no speculative traits*.

**Implement exactly:**

1. Remove the current fixed trio `agent · model · working` as the **entire footer contract**. Implement a pure `FooterFacts → Vec<FooterSegment>` projection with explicit semantic IDs, style roles and optional actions. Fields: active agent, model/provider/variant/effort, execution state, queued count, current goal if server-confirmed, current context tokens/percentage when calculable, lifetime input/output token usage, server-reported session spend, freshness/offline marker and pending input when actionable.
2. **Use the existing shared selector** `client-core/src/usage.rs::usage_snapshot()` wherever a resident session view exists, and its `projection::usage::UsageSnapshot`. The code already carries `SessionSummary.cost`, `SessionSummary.tokens` and modeled context occupancy. Current context is **latest measured step vs that step's model limit**; it is not lifetime token count. Completed compaction changes the occupancy boundary but not session totals. If no verified limit is known, show current tokens without a percentage. If usage is unavailable or stale, say so rather than displaying zero or fresh-looking data.
3. Define a deterministic width-priority table akin to original `footerSegments()`, but tune it to the ZIP's compact status-line discipline. **At ordinary 100–120 columns keep agent, model/variant, state, context, lifetime tokens and spend visible** where source data exists. At 80, keep agent, shortened model, status, context or tokens, spend. At 50, retain a distinguishable agent/variant and usable token/spend figures. At 40 or narrower, degrade to a stable minimal state without horizontal overflow; `/status` reveals omitted detail. Priorities must be documented and tested.
4. Token accounting must not double-count cached reads or reasoning. Use existing `TokenUsage` definitions and tested display rules; provide `in/out` where total semantics are uncertain. Costs are USD as **reported by server**, not real invoice promises. Server-reported 0 is `$0.00`; absent data is `—`/`not reported`.
5. Assign mouse hit rectangles only to visible footer segments, after width degradation. Click agent → agent chooser; model/variant → picker; context → usage/status. Every action must have a keyboard/slash equivalent and a typed route owner. A click on separator, empty space, or truncated-away action must do nothing. The second click should toggle only its matching picker, never dismiss permission/form or submit an input.
6. Distinguish backend status (`working`, `retrying`, `needs input`, `offline`, `unauthorized`, `stale`) from a transient notification. Don't replace canonical state with a brief “success” toast; use a separate bounded notice overlay where appropriate. A background session must show **its own** usage when reattached, not that of the last active server.
7. Keep the footer exactly one row even during asynchronous model/catalog loading. Render `model loading` or `unavailable` when truthful, reserve the location, and update the text without shifting transcript/composer geometry.

**Illustrative target, showing only available verified fields:**

```text
build · qwen/model#high · working · ctx 42% · 84k in/12k out · $0.38
```

Colors: agent identity may be subtly distinct; context warning only when near limit; everything else stays predominantly muted. Do not use a multicolored dashboard or full-background badges.

**Deliverables:** pure width-aware footer selector and tests at every size; bound `FooterSegment` hit testing; context/usage/stale unit tests; focus/route safety tests; snapshots for selected/active/unknown-model cases.

**Avoidables:** no calculations from visible transcript length; no hardcoded percentage thresholds presented as official model quota; no `cost.unwrap_or(0)`; no footer `format!()` scattered through draw paths; no permanently expanded status box.

**Regression traps and acceptance:** test pending compaction, after compaction without a new step, different models within one session, local zero-priced model, missing model metadata, stale reconnect, two servers, resize at 39/40/49/50/79/80/99/100 columns; footer remains one line, preserves correct ownership, and all visible controls do what they claim.

### Task 15 — Rebuild the composer as a stable, rich but restrained input surface

**Dependencies:** 01, 14; may proceed in parallel with 03–13 once shared contracts are fixed. **Files:** `margarita/src/editor.rs`, `margarita/src/app/draw.rs` (`composer_lines`, `prompt_box`, `render_conversation`, `render_overview`), `margarita/src/app.rs` (keyboard, paste), `margarita/src/catalog.rs`, `core/crates/client-core/src/composer_intent.rs`, `core/crates/client-core/src/composer_action.rs`, `core/crates/client-core/src/attachment.rs`; TS `src/ui/composer-view.tsx`, `src/domain/composer.ts`, `src/app/key-router.ts`, `docs/06-composer-and-keymap.md`. **Audit:** A06 §§1–10 (*input anatomy, caret, suggestions, modes, queue, history, height*); A07 §3 (*overlay positioning*). **Style:** G *Small leaf modules*, *borrowing*, *prefer enums for modes*, *no unbounded allocations in hot input*, *document context-sensitive key rules*.

**Implement exactly:**

1. Preserve the original **thin-rule composer** and correct minimum geometry. Its single-line state has one prompt line bounded by two subtle rules; additional lines appear only when entered, up to a documented cap; overflow scrolls **inside the composer**, not into the transcript or over the footer. The first press of Enter should not unexpectedly resize, submit twice, or move the transcript because a notice appeared.
2. Reuse `Editor`'s already tested grapheme-aware insert/backspace/delete/move operations. Extend it only where essential: vertically moving the caret through multiple wrapped lines, Home/End consistency, prompt history at line boundaries, selection and paste; each new operation gets pure unit tests. Never treat Rust UTF-8 byte index as a terminal column or split a grapheme during scrolling/caret paint.
3. Implement a visually stable **in-cell caret** for terminal renderers where hardware cursor jumps/flicker. It must change cell style, not insert an extra character or change wrapping. If using the terminal hardware cursor for accessibility/IME, coordinate the two so there are no stray bars in transcript rows. The original TS `caretPaint()` and ZIP's cursor design are the references. Reduced motion should avoid blink without hiding the caret.
4. Restore semantic placeholders: in conversation, a prompt appropriate to conversation state; in overview, `New session in <actual chosen project>`; when queued messages exist, a clear queue status without replacing the user's text; when a form/permission is waiting, a visible way to open it. `overview` alone is an inadequate placeholder. Keep hints dim and short.
5. Integrate **slash and `@` completion** in a bounded suggestion surface. Recognize real OpenCode v2 command/catalog data through existing `client-core`/runtime; support keyboard selection, Escape, paste, progress/loading/error, and the user's configured key semantics. While suggestions are open, they own navigation keys; sending a normal prompt cannot accidentally activate a suggestion. Suggestions must not consume a persistent row when closed.
6. Render an attachment strip/chips only for real admitted/local attachments, with file name/type and a remove action, not a fake `[file]` string. Clipboard paste of multiline text must never auto-submit. If image/file clipboard support requires platform capability, report it accurately and keep text paste functional; do not pretend to support binary data with no transport path.
7. Make model/agent/effort controls reachable from footer and composer keybindings, but do not put multiple always-visible picker buttons into the prompt body. The user's chosen model/effort must be reflected in next-turn dispatch; user-visible selection should never say success if the server rejected the change.
8. Preserve draft ownership for every route and qualified session. Switching overview/conversation, model picker, pending form, jobs or Changes does not clear a draft. Async external editor or clipboard results must be bound to the draft generation and originating host, never overwrite a different session's draft.
9. Keep **focus visibly distinguishable**: composer focus versus overview list, modal versus transcript inspection, disabled pending send, queue versus steer. Use minimal emphasis, not animated glowing borders or conflicting colored state bars.

**Deliverables:** tested multiline editor, prompt layout/calculation, caret states, suggestion/completion presenter, real attachments if transport supports them, route/ownership tests, 40/80/120-column snapshots for one-line, 12-line and 100-line drafts.

**Avoidables:** do not port the ZIP's 2,340-line `PromptInput.tsx` as a Rust monolith; do not implement unrequested voice/Vim UI as part of this pass; no hardcoded 5-row reservation that hides long suggestions; no fake model selection; no cursor glyph that shifts text one cell.

**Regression traps and acceptance:** emoji/combining characters/tabs/CRLF, very long unbroken lines, paste during modal, paste while switching hosts, completer late reply, 40×12 resizing, queued prompt and long draft together, no stray caret in transcript, no entire-window jump on one animation frame.

### Task 16 — Fix queued, steered and background prompts without duplicating server truth

**Dependencies:** 02, 11–12, 14–15. **Files:** `margarita/src/app/queue.rs`, `margarita/src/app/operations.rs`, `margarita/src/app.rs`, `margarita/src/app/draw.rs` (`render_queued`, `queued_hint`), `core/crates/client-core/src/composer_action.rs`, `core/crates/client-core/src/composer_intent.rs`, `core/crates/client-core/src/admission.rs`, `core/crates/runtime/src/snapshot.rs` (`inbox`); TS `src/ui/queued-preview.tsx`, `src/app/submission-admission.ts`, `src/app/key-router.ts`, `docs/06-composer-and-keymap.md`. **Audit:** A06 §§6–9 (*queued messages, stash, notifications, history*), A09 §4 (*priority/invalidations*). **Style:** G *Enums over bool*, *error reporting/Result*, *qualified ownership*, *no implicit cross-target fallback*, *deterministic state tests*.

**Implement exactly:**

1. Show a compact FIFO queued-message preview **above**, not within, the composer. It includes the first pending prompt, real queue size, and accurate send-now/inspect/cancel affordances. A collapsed preview never replaces the active input text. When expanded, it paginates the server's authoritative inbox in order.
2. Preserve the shared semantic distinction: **Enter while busy queues** by configured default; explicit steer attempts to affect the current turn where supported; Slash commands must not be blindly queued as chat text; backend admission and delivery are authoritative. If terminal cannot distinguish Ctrl+Enter, provide working `/steer` or tested alternative, not a misleading shortcut hint.
3. Use `client-core`'s action/admission lifecycle, including captured source server/session/generation. Do not infer success because HTTP request started or because optimistic UI state was set. On uncertain delivery, reconcile rather than blindly retrying a mutation. A cancelled queue item must be server-confirmed before disappearing as completed action.
4. For background execution, distinguish navigating away from a session from **actual shell backgrounding**. Leaving the session does not call `session.background`. A backgrounded shell retains its owning tool, output and lifecycle, and its hint/confirmation appears adjacent to that tool, never as a floating generic notification under the wrong turn.
5. Implement a tiny typed notice policy: `info`, `warning`, `error`, `needs input`, `delivery pending`, each with source/epoch/TTL or settlement condition. Queue/permission errors take precedence over decorative tips; no global unmanaged timer or stale late notification that resurrects a dismissed modal. Use the ZIP's notification priority concept but not its buggy module-global timer implementation.
6. Preserve draft and focus when queue size changes, shell completes, model catalog refreshes, or a second client answers a permission. A remote event may update the notice/footer but must not steal keyboard focus or scroll to bottom.

**Deliverables:** one authoritative queued view, typed optimistic/settled state, message/action tests with fake server, queue and warning snapshots, exact bind target tests for multiple connected servers.

**Avoidables:** no local pseudo-inbox competing with server order; no blind retry after uncertain send; no `Ctrl+Enter` hint unless the terminal decodes it; no server work stopped on route exit; no mixing shell and prompt queues.

**Regression traps and acceptance:** multiple clients queue concurrently; disconnect after send admission; cancel after another client already delivered; rapid session A→B switching; short notice after long draft; no lost queued message, no duplicated send, no wrong-host mutation, no editor content moved because queue preview changed.

### Task 17 — Restore the responsive Ctrl+O-adjacent session overview experience

**Superseded (2026-12-22):** the overview now opens with current work, then recent sessions, then folded projects, and takes the mouse. The layout rules below are history; `session_overview.rs` and its tests are the reference.

**Dependencies:** 00, 01, 05, 14–15. **Files:** `margarita/src/session_overview.rs` (`render`, `tabs`, `project_item`, `session_item`, `ListState`), `margarita/src/app/draw.rs` (`render_overview`), `margarita/src/app.rs` (`overview_key`), `core/crates/client-core/src/overview.rs`, `core/crates/client-core/src/overview_coordinator.rs`; TS `src/ui/overview-view.tsx`, `src/domain/overview-row-layout.ts`, `src/domain/overview-groups.ts`, `src/app/overview-projection.ts`, `docs/04-navigation-overview.md`. **Audit:** A06 §§1, 3, 9 (*composer continuity and search*), A07 §3 (*focus/modal layout*), A09 §1 (*status density*). **Style:** G *Borrowing not unnecessary cloning*, *small leaf modules*, *named selection state*, *no hidden fallback*.

**Implement exactly:**

1. Retain existing **five filters** All/Local/Remotes/Active/Needs input and project-grouped sessions. Source data must remain `client-core`'s qualified, freshness-aware overview: never merge projects or sessions by basename alone and never label stale remote jobs as live/active.
2. Port/adapt the TS pure width logic: `overviewContentWidth`, `overviewColumnBudgets`, `layoutOverviewTabs`, `layoutOverviewRow`, `layoutProjectHeader`. At ≥80 columns, show legible status plus age. On narrow widths degrade **full status → age only → no status**, while keeping dot and title. Filter labels shorten but **counts remain correct**. Titles wrap to at most two logical rows; long project paths clip from the left to preserve informative suffix, not from the right to hide folder identity.
3. Keep a **persistent selection and viewport offset**. Current Rust `render()` creates a fresh `ListState` every frame; do not discard its scroll offset. Use state keyed by selected session/project, and ensure selected row stays visible without scrolling on unrelated activity updates. When a project expands/collapses, retain the nearest sensible focused row.
4. Separate three focus targets visibly: filter tabs, session list, and new-session composer. Up/Down and Tab must have explicit precedence. Typing a printable character while the list is focused moves to the composer and inserts it; Enter on a **session** resumes it; Enter on nonempty **composer** creates in the selected project and sends the prompt. Never repurpose Ctrl+O as overview navigation—it toggles transcript Detail only while in a conversation.
5. Replace `working in <folder>` with an explicit `New session in <folder>` placeholder, always grounded in the **actual target project**, not global cwd. Make project destination change visible and user-controlled; a highlight on a session does not silently retarget a new-session draft.
6. Show real parent/child context and statuses (`working`, `needs input`, `failed`, `idle`, `stale`, `offline`) with a quiet single status marker, not animation/badges on every row. A project header may have one restrained color badge as the TS original does, but keep contrast and theme uniform; don't create a rainbow grouping system.
7. Long list behavior: collapsed six sessions/group; explicit Show more/less/Older/Newer controls with correct source counts; bounded pages; list search and loader/error feedback. A remote-server restore should not make all project groups vanish from a stale snapshot without warning.

**Deliverables:** persistent overview view state, responsive layout helpers, list/composer focus tests, 1/100/2,000-session snapshots and measured navigation behavior, user-visible state and remote semantics tests.

**Avoidables:** no one-line title truncation at 80 columns if two rows are available; no forced 22-cell status column at narrow width; no list offset reset every redraw; no project guessed from current CLI cwd when resuming a different host; no fake “open now” or active status.

**Regression traps and acceptance:** 40×12/80×24, two repos same name on different servers, filter switching with selected row, dynamic status updates while scrolled, thousands of sessions, renamed/moved project, restored paired host, no inadvertent send or resume when focus differs.

---
## Phase IV — interaction quality, text quality, theming, performance

### Task 18 — Repair modal, permission, form and picker layouts as one coherent interaction system

**Dependencies:** 05, 14–17. **Files:** `margarita/src/app.rs` (`Route`, `key`, precedence), `margarita/src/app/draw.rs` (`Permission`, `Question`, `Catalog`, `Help`, `Status`, `Search`, `Export`), `margarita/src/question.rs`, `margarita/src/catalog.rs`, `margarita/src/jobs.rs`, `core/crates/interactions/`, `core/crates/client-core/src/` (target/admission outcomes); TS `src/ui/overlays.tsx`, `src/app/key-router.ts`, `src/domain/form.ts`, `docs/12-permissions-and-safety.md`. **Audit:** A07 §§1–5 (*bounded dialog shell, separate modal/overlay roles, permission affordances and explanatory input*), A06 §5 (*suggestion precedence*). **Style:** G *Explicit enums and typed errors*, *single reason to change*, *document side effects*, *prefer pattern matching*, *no unwrap of untrusted input*.

**Implement exactly:**

1. Define and test **one input precedence chain**: active permission/form/modal → focused popup/completion → keybinding/global action → composer editing → transcript/overview navigation. A modal cannot be bypassed by a footer click, mouse scroll, paste or unrelated keyboard shortcut. Escape closes one applicable level without losing unsubmitted answers.
2. Build a small, reusable Ratatui **dialog geometry policy**, not a new widget framework: title/description, bounded body, selected row, action hints and error notice. Use the terminal's actual available `Rect` and reserve minimum useful body height. At 40×12 switch to a single-column/full-height mode if a centered panel would leave no usable content. Do not stack five nested borders.
3. Make permission prompts show the actual action, target/resources, allow/deny options, scope (“once” vs persistent only when wire supports it), pending state, reason and server identity. Show sufficient context before binding an approval key. Default state must not approve by accidental Enter. Any opaque/unknown action receives cautious, truthful fallback UI.
4. Preserve `QuestionView`'s typed validation and captured form identity. Add visibly distinct field focus, option selection, multiselect check state, custom text, required-field errors, scroll position and a clear submit/decline action. Dynamic/hidden fields must not cause a stale answer to be sent for a replaced form. Do not convert a permission into a generic text-only notification.
5. Model/agent/effort pickers must show the current selection, only actual catalog options, variants, loading/unavailable reasons and selected-row position. Keep selection in view; handle rapid open→dismiss→new session without stale response overwriting the picker. A change is confirmed only after its owning server reports success.
6. Search, Help, Export and Job detail routes should use the same **focus, footer/hint, navigation and dismissal grammar** without changing their domain workflows. Export file conflicts and failure notices must remain explicit; never write over an existing export without deliberate confirmation.
7. Use the ZIP's compositional dialog idea, but **do not** reproduce its three disconnected overlay contexts, duplicated picker implementations, or special-case keyboard behavior. The Ratatui app already has an explicit `Route` enum: make route and modal ownership unambiguous there.

**Deliverables:** dialog layout helper and tests, route/key precedence matrix, permission/form/picker screenshots at 40/80/120 columns, cancellation and stale-response regression tests, consistent non-disruptive help/status notices.

**Avoidables:** no generic “allow” key outside permission focus, no per-modal ad-hoc hotkey parsing, no invisible focused control, no late-created modal after dismissal, no loss of composer text when an overlay is opened or closed.

**Regression traps and acceptance:** 40×12 permission with long path, missing model catalog, fake-server permission answered by another client, form replaced mid-edit, pasted text during modal, double-click on footer, 100-option picker, cancel with partial input; exact session/epoch ownership remains correct and every modal has a keyboard-only completion/cancel path.

### Task 19 — Improve Markdown, code blocks, search and selectable text without loading the whole history

**Dependencies:** 02, 05–06, 09. **Files:** `margarita/src/transcript/markdown.rs`, `margarita/src/transcript.rs` (`wrap_text`, `sanitize`, `source_item`), `core/crates/projection/src/search.rs`, `core/crates/projection/src/inspection.rs`, `margarita/src/app.rs` (search/copy), `margarita/src/print.rs`; TS `src/ui/transcript-view.tsx` (`MarkdownBody`), `src/domain/sanitize-text.ts`, `src/domain/text-width.ts`, `docs/05-conversation-rendering.md`. **Audit:** A08 §§1–5 (*lex/cache, table renderer, highlighting, message roles, virtualization and raw copy*), A02 §3 (*result search fidelity*). **Style:** G *Borrowing*, *small pure parsers*, *document why formatting is cached*, *keep iterator chains readable*, *never panic on external input*.

**Implement exactly:**

1. Keep `pulldown-cmark` as the parser and improve the **semantic layout** rather than replacing it with ad-hoc regular expressions or a React/ANSI bridge. Implement coherent heading spacing/weight, paragraph breaks, emphasis, strikethrough, links, quotes, ordered/unordered and nested lists, fenced code, inline code, and rules. Include a plain fallback for unsupported Markdown constructs.
2. Upgrade fenced-code blocks: preserve literal content and indentation, infer syntax only from an explicit fence language, add a restrained code style and bounded horizontal clipping/wrapping policy. Highlight only visible lines; cache syntax runs by `(source revision, language, theme, width)` and keep the raw source independently copyable. The ZIP's cache/highlight separation is the model; do not duplicate its two divergent code renderers.
3. Fix Markdown tables with a single width-aware renderer: measure cell display widths (not bytes), compute bounded column widths, align cells consistently, and degrade to stacked key/value or clipped rows when too narrow. Do not rely on simple `' │ '` separators and let `wrap_text()` scramble columns. Include markdown inside table cells only if safely supported.
4. Preserve **Unicode and terminal safety**: grapheme clusters, combining marks, East Asian wide cells, tabs, zero-width characters, bidi controls, embedded `\r`, and untrusted ANSI are correctly sanitized or rendered as visible placeholders. Do not allow OSC 52 clipboard, terminal-title escape or cursor motion through server text.
5. Render user messages, assistant text, reasoning, notices and tool output with consistent gutters and spacing. Don't hide a one-line assistant progress message because it looks “unimportant.” User and assistant roles have distinct but restrained visual hierarchy. User background shading must match the allocated row rectangle if used, not leave ragged fragments at the line end.
6. Search should use **canonical message/part text**, not the display-clipped preview or a globally reconstructed colored string. Search hits identify their original tool/message, reveal it, and anchor it in the viewport; no phantom hits indexed from hidden content without a way to inspect the source. Copy/export should return full safe raw content rather than Markdown styling escape sequences.
7. Preserve noninteractive `margarita/src/print.rs` output behavior. Interactive Markdown improvements must not force a Ratatui terminal renderer into headless printing or change export format without an explicit compatibility revision.

**Deliverables:** fixture corpus of Markdown/code/table/Unicode attacks, measured layout tests, highlighter-on/off screenshots, searchable long transcript tests and exact copy/export regression tests.

**Avoidables:** no “sample first 500 chars then skip Markdown” heuristic—the ZIP identifies this as a bug; no synchronous parsing of the full 10,000-message transcript per keystroke; no ANSI roundtrip just to color plain code; no arbitrary HTML execution; no false line counts after wrapping.

**Regression traps and acceptance:** late Markdown heading after 1,000 chars still formats, loose lists keep bullets, code fences preserve backticks and Unicode, a 40-column table remains usable, search target in a collapsed tool can be reached, copied content matches canonical source, no stray terminal escapes.

### Task 20 — Unify terminal theme tokens, notice hierarchy and visual rhythm

**Dependencies:** 01–02; work in parallel with task-specific renderers, then integrate after 09 and 14–19. **Files:** `margarita/src/app/draw.rs` (hardcoded `MUTED`, `ACCENT`), `margarita/src/transcript.rs` (`row_style`, diff colors), `margarita/src/session_overview.rs` (project badges/status), `margarita/src/changes.rs`, `margarita/src/catalog.rs`, `margarita/src/question.rs`, `core/crates/design-tokens/`; TS `src/ui/theme.ts`, `src/ui/agent-color.ts`, `src/ui/composer-view.tsx`; TS `docs/13-usage-footer.md`. **Audit:** A07 §1 (*semantic theme primitives*), A09 §§1–4 (*theming/status/notifications*), A05 §2 (*diff palette*). **Style:** G *Small modules by responsibility*, *avoid globals that drift*, *named fields*, *document public invariants*.

**Implement exactly:**

1. Introduce one **terminal-only semantic theme mapping** for `text`, `dim`, `muted`, `accent`, `accentLight`, `user`, `userBackground`, `success`, `warning`, `error`, `selection`, `border`, `diffAddedBackground`, `diffRemovedBackground`, `code`, and optional agent identity accents. Derive from the original TS palette as a baseline; adjust within a single reviewed design specification, not per file. `core/design-tokens` is currently Geist/desktop-oriented; reuse compatible **semantic meanings**, not desktop colors or GPUI types by force.
2. Implement truecolor, ANSI-16/256 and `NO_COLOR` fallbacks with explicit behavior. In no-color mode, **symbols and status words** carry meaning. Do not emit truecolor escape assumptions into an ANSI-only terminal. Check contrast of colored foreground on both terminal default black and white backgrounds.
3. Apply one spacing scale to transcript blocks: top margin for distinct messages, no blank line between a tool header and its result continuation, indented child rows under their owner, and a consistent single-line footer. In Detailed, keep greater density without losing hierarchy. No extra boxes around routine activity; reserve borders for genuinely separate dialogs/review views.
4. Keep activity, success, warning and failure styling consistent across **overview, transcript, jobs, modal, shell and diff**. One event is not red in Jobs and yellow in the transcript without explicit reason. Centralize status-to-style and small glyph vocabularies; ensure an unactionable stale status does not look like a live approval request.
5. Fix notices and transient tips with a bounded priority policy (action needed > error > warning > information > decorative tip), stable expiration/clear conditions and no vertical jitter. Move neutral status detail to `/status` rather than permanent colored banners. Reserve a row only when a real notice needs it; do not continuously steal a row from composer every spinner tick.
6. Do not mimic another company's logo, proprietary animation frames, badges or typography. Keep the existing Margarita ASCII cat and restrained terminal personality, but inherit the ZIP's **consistency, strong alignment and performance discipline**. Provide a direct screenshot review gate before introducing new iconography or interaction chrome.

**Deliverables:** one theme module with snapshot table, theme mapping tests and centralized status vocabulary; screenshots of the same transcript, overview, diff and modal under dark/light/no-color; documented spacing geometry and approved visual evidence.

**Avoidables:** no arbitrary `Color::Red/Green/Yellow` sprinkled across new renderers; no oversaturated red/green diff wall; no GUI gradients or desktop-style rounded cards; no color reliance for failures; no new font files/assets or copying third-party visual assets.

**Regression traps and acceptance:** same status gets same glyph/word/style in every view; no-color remains fully usable, contrast is sufficient, dark/light diff backgrounds remain legible, changing theme invalidates only theme-sensitive caches, narrow width never loses content to new padding.

### Task 21 — Remove remaining hot-path full-history work and keep animation leaf-only

**Dependencies:** 02–05, 07, 09, 11, 13, 19–20. **Files:** `margarita/src/transcript.rs` (`source_item`, `row_style`, `row_lines`, `render_tail`, `render_anchor`), `core/crates/presentation/src/transcript.rs` (incremental reconciliation, content rev), `core/crates/projection/src/viewport.rs`, `core/tools/bench/`, `margarita/src/app.rs` (event loop), `sandcat/apps/desktop/src/transcript_surface.rs`; TS `src/domain/transcript.ts` (`createTranscriptProjector`, `windowNodes`), TS `docs/27-performance.md`. **Audit:** A01 §§1, 5 (*offscreen clock*), A08 §5 (*height cache + virtualized mount*), A09 §1/§6 (*prevent animation/logo invalidating full screen*). **Style:** G *Avoid Rc/Arc by default but permit justified shared immutable ownership*, *prefer borrows*, *document performance-sensitive code*, *clear direct loops*, *no blind clones*.

**Implement exactly:**

1. Add **instrumentation before optimization**: time spent receiving/normalizing an event, creating changed presentation rows, laying out text/diffs, painting visible cells, terminal flush and input handling. Record per-frame timing and changed visible row count. Test 1,000/10,000/50,000-message sessions and a session with one live 1MB tool payload.
2. Remove the reverse linear scan in `TranscriptView::source_item()` and `row_style()` for each visible row. Maintain a source-ID → canonical-item index/reference that is updated with a new canonical snapshot/revision; lookups must be expected O(1) or similarly bounded and must never use stale pointers after snapshot replacement. Reuse shared data without cloning the entire history on each event.
3. Enforce a **single total physical-row budget** for activity-group display and a separate budget for each expanded leaf; Task 09's diff preview and Task 07's execute children participate in aggregate accounting. Add per-row height measurement/cache so `render_tail()` and `render_anchor()` do not re-wrap all history on a spinner redraw.
4. Invalidate cached layout only when one of its real inputs changes: `(semantic ID, content revision, viewport width, mode, expansion, theme, layout policy)`. Cap cache memory. Width/Unicode/animation states must be represented correctly; preserve unrelated items during append, prepend and toggle.
5. Reconcile **only the changed suffix** when the server appends a tool or streamed text; fall back safely on non-tail replacement/reorder/compaction. Verify the shared `ListPlan` and presenter ID stability, not only the full rendered text. Do not hide a correctness failure with a hash collision or pointer identity shortcut.
6. A spinner/color tick must update **only the visible activity row's cell content**, with no repeated Markdown parse, syntax-coloring, diff-parse, source scan, or allocation proportional to history. If Ratatui still produces a frame buffer, make expensive row/layout materialization cached and ensure terminal diff-flush writes only changed cells. Do not fork Ratatui merely to duplicate the ZIP's Ink blitter.
7. Keep scroll and overview responsive while a server streams background activity. Coalesce update bursts without dropping distinct canonical events, and keep input processing from starving; test a long output stream while typing a multiline prompt and scrolling historical messages.
8. Measure before/after and set **performance gates relative to Task 00's baselines**: zero work proportional to all loaded messages on ordinary spinner ticks; no more than a small, documented regression in p95 input-to-visible latency and frame time; stable resident memory during 10,000 repeated animating updates. Choose numeric millisecond thresholds from measured hardware rather than inventing unsupported baseline numbers.

**Deliverables:** trace/benchmark harness and test fixtures, indexed item access, bounded layout cache, perf report across scenarios, budget tests and a table of allocations/row work before and after.

**Avoidables:** no unconditional `Arc::clone` of every transcript row per frame, no global cache without eviction, no performance fix that drops errors/assistant text, no huge `Vec<Line>` made for offscreen diffs, no 60fps whole-window wakeup for a four-frame spinner.

**Regression traps and acceptance:** streaming while reading history never jumps; 10k loaded rows does not make typing gradually slower; 50k-row session remains usable with bounded visible layout; `Ctrl+O`, resize, expand and prepend invalidate exactly the necessary cache portion; offscreen animation and completed markers stop repainting.

### Task 22 — Finish keyboard, mouse, terminal capability and accessibility parity

**Dependencies:** 04–05, 14–20. **Files:** `margarita/src/app.rs`, `margarita/src/app/draw.rs`, `margarita/src/catalog.rs`, `margarita/src/session_overview.rs`, `margarita/src/editor.rs`, `margarita/src/transcript.rs`, `margarita/src/main.rs`, `core/crates/platform-api/`; TS `src/app/key-router.ts`, `src/domain/keymap.ts`, `src/ui/selection-text.ts`, `docs/06-composer-and-keymap.md`, `docs/14-terminal-platform.md`. **Audit:** A06 §§2, 5, 7–10 (*caret, suggestions, history, Vim warning*), A07 §§2–4 (*input/focus*), A09 §2/§6 (*terminal capability probing/fallback*). **Style:** G *Small explicit APIs*, *enums for target/action*, *No panics*, *Document failure behavior*, *Test platform boundaries*.

**Implement exactly:**

1. Audit and document one **keyboard map** against original Margarita's actions, preserving intentional Rust additions and server v2 differences. Include: Ctrl+O, group/tool focus, disclosure, nested child paging, Ctrl+Home/End, PageUp/Down, history, interrupt vs exit, Shift+Tab agent, model/effort, help, queue/steer, form/permission, copy/paste, search, new session and overview. Include fallback sequences for terminals that do not report Ctrl+Enter distinctly.
2. Separate **keyboard command routing from terminal drawing**. Use the current `Route` enum plus focused subtarget. Printable chars in a nonempty composer must never be interpreted as tool navigation shortcuts. A pending modal owns Esc/Enter before the composer; overview and transcript own PageUp only when focused appropriately.
3. Maintain accurate per-frame hit maps for visible rows, tool disclosures, footer segments, tabs and dialogs. Clicking a tool row must use its exact source ID; clicks on adjacent cells must not activate another row; a resize invalidates outdated hit coordinates. Mouse wheel scroll respects focus and current region; text selection/copy, if supported, must not accidentally trigger a tool action on release.
4. Support bracketed paste, CRLF normalization and safe text insertion. The original contains a broad clipboard/selection design; port only features that have a verified platform and transport implementation, and provide truthful limitations otherwise. If auto-copy/right-click paste is enabled, guard it from modal dismissal and wrong-target session ownership.
5. Detect terminal size/capabilities through available safe signals and honor `NO_COLOR`, reduced motion and Unicode fallback. Test Windows Terminal/PowerShell and at least one other real terminal emulator; record which extended key protocols are actually available. Never claim a binding works just because `KeyCode` has a matching variant.
6. Accessibility: every colored marker has a textual or symbolic equivalent; visible focus remains readable; reduced motion stops animations; help lists only actual working actions; export/print allows a flat readable transcript; keyboard-only operation reaches every tool, diff, queued item, picker and form.
7. Do not change the OpenCode service's configuration, its launch state or OS terminal preferences as part of interface testing. Terminal detection and keyboard fallback remain local to marg-rs.

**Deliverables:** one audited keymap and precedence matrix, end-to-end simulated key/mouse tests, terminal capability table, keyboard-only walkthrough evidence, reduced-motion/no-color screenshots and paste/selection negative tests.

**Avoidables:** no untested Ctrl+Enter as the only steering action; no fake mouse hover selection, no raw terminal escape injection, no newly persistent key-hint bar, no clicks that depend on text substring matching, no keyboard shortcuts silently stolen from the draft editor.

**Regression traps and acceptance:** tool focus while composer contains `[` and `]`, modal over a live session, paste with multiple Unicode graphemes, switching host with pending clipboard read, mouse click after resize, 40×12 no-color terminal, Ctrl+C with running process versus idle app; every action targets the intended owner or safely does nothing.

---
## Phase V — proof, review and stopping conditions

### Task 23 — Perform an adversarial full-client parity review and close the migration

**Dependencies:** 00–22. **Files:** all changed Rust modules; `core/tools/fake-server/`, `core/tools/core-consumer/`, `core/tools/bench/`; `margarita/src/main.rs`, `margarita/src/app.rs`, `margarita/src/print.rs`; Sandcat independent consumer; TS `docs/15-testing-acceptance.md`, `docs/27-performance.md`, `docs/29-characterization-inventory.md`. **Audit:** all A01–A09, prioritizing A05/A02/A03/A06/A01/A08. **Style:** G *Use the right per-codebase test framework*, *Use context strings to clarify assertions*, *When and how to write documentation*, plus all repo code quality rules.

**Implement exactly:**

1. Rerun the **identical Task 00 fixture corpus** on current marg-rs and compare both semantic results and terminal-cell outputs. Keep a side-by-side record of TS baseline, ZIP design principle applied, Rust screen before, Rust screen after, and why any deliberate divergence is an improvement. Do not claim parity based only on screenshots; navigation/action behavior and backend truth are part of the contract.
2. Conduct a manual walkthrough in a real Windows terminal: create/resume session; model/agent/effort choose; enter multiline Unicode prompt; queue while busy; steer; run many tools; inspect collapsed group; expand one tool; toggle Ctrl+O; open diff; return with exact viewport preserved; background a shell; inspect background job; switch sessions/servers; resolve permission and form; use overview and search; copy/export; disconnect/reconnect. Record failures by source ID and route rather than “UI felt weird.”
3. Run a **full freshness and race matrix**: two servers with overlapping session IDs, wrong/expired credential, offline cache and reattach, late catalog/diff/permission response, session moved between projects, child session return, compaction, tool output growth, duplicate or missing SSE updates, navigation during in-flight paste, and independent second client modifying shared state.
4. Measure input-to-visible latency, frame/formatting work, memory growth, total cells flushed and scroll-anchor stability at sizes `40×12`, `80×24`, `120×35`, and `160×48` with 1k/10k/50k messages. Compare metrics against the initial capture. Demand a documented, investigated cause for a major regression; do not waive performance because the UI looks better.
5. Run required verification for **Core**, **marg-rs**, and **Sandcat** whenever shared crates changed. Examine dependency graphs. Execute the independent consumer test. Produce a negative build proof showing the terminal does not pull GPUI, and Sandcat does not pull Ratatui.
6. Review and fix unsafe or misleading UI: untrusted ANSI/Markdown, output truncation, mouse hit rectangles, permission approval confirmation, wrong-server operations, stale usage, duplicate notice, fake context/money, raw transcript copying, crash on invalid UTF-8, and fixed-width overflow. Exercise reduced motion and `NO_COLOR` in every surface.
7. Inspect every new public Rust API and hot path against the project style guide. Remove magic booleans, unbounded clones, unrelated catch-all utilities and unused flags. Split large files **by ownership and reason-to-change**, not arbitrary 200-line targets. Verify docs describe invariants, error cases, cancellation and invalidation.
8. Present user-reviewed screenshots and a **remaining-gap ledger**. Anything still materially worse than TS or inconsistent with the ZIP-inspired design must be assigned a source-linked next action; do not silently mark it “parity achieved.” Commit only reviewed changes and final evidence.

**Deliverables:** final issue-by-issue matrix, screenshot/buffer comparison set, benchmark report, green commands and platform notes, dependency proof, acceptance walkthrough, source-to-audit crosswalk, and a short list of consciously deferred work (if any).

**Avoidables:** no claiming 100% parity without live terminal testing, no sweeping refactor on the last task, no snapshot-update-only fixes, no “probably fine” for untested cross-server behavior, no new v1 compatibility hacks, no dependency on a specific developer machine's terminal theme.

**Regression traps and acceptance:** all P0 and P1 cases in the original defect ledger have passing and reviewed proof; no new editor, multi-server, approval, queue, or scrolling regression; no unresolved file/diff rendering overflow; no mixed terminal/desktop dependency; performance remains within reviewed gates. If one criterion fails, the migration is not complete—repair the failed component, rerun its dependent tasks, and recapture evidence.

---

## Execution order and review gates

**Do not run all tasks concurrently.** The shared presentation contract determines the later terminal renderers. The following ordering keeps each milestone reviewable and reduces churn:

| Milestone | Tasks | Required proof before continuing |
|---|---|---|
| **M0: Baseline and boundaries** | 00–01 | Current source/SHAs, fixture corpus, visual baseline, three-workspace build rules |
| **M1: Semantic correctness** | 02–05 | Typed rows, correct grouping, genuine Ctrl+O, anchor stability, both-client Core tests |
| **M2: Evidence rendering** | 06–11 | Tool and nested result inspection, diff correctness/geometry, Changes reviewer, shells; screen approval |
| **M3: Continuous work + prompt** | 12–16 | Delegate/job truth, running marker, footer usage/cost, composer, queue and notices; screen approval |
| **M4: Remaining routes and polish** | 17–20 | Responsive overview, modal/picker safety, Markdown, theme, high-contrast/no-color; screen approval |
| **M5: Long-session and final parity** | 21–23 | Perf report, cross-platform key tests, adversarial review, all P0/P1 defects closed |

Tasks 06–07, 08–10 and 11 can have independent implementers **after** M1's model is approved, but they must not change shared types independently without integration. Task 14's pure data selector may be prepared early, but terminal hit-testing and layout must use the final composer/footer geometry. Theme tokens in Task 20 should be specified early and frozen by the diff/composer milestone; Task 20's cross-surface cleanup occurs after those renderers exist. Never leave both old and new diff or tool renderers live indefinitely: replace one path only after tests prove the new one, then delete the duplicate.

### Individual task report template (required from the implementer)

For **every** Task NN, submit a task-completion record with these fields:

```text
TASK NN — exact descriptive title
BASE SHA / NEW SHA:
Files changed:
Reference lines consulted: S file:line, T file:line, A0x section/line, G section
Behavioral contract and source-of-truth:
What was implemented (exact functions/types):
What was intentionally not implemented:
API/dataflow boundary after change:
Deterministic positive tests:
Deterministic negative and race tests:
TestBackend snapshots (path/size/mode):
Real-terminal screenshots or explanation why unavailable:
Performance before → after (if applicable):
Build/test commands and exact results for core/margarita/sandcat:
Known regressions and follow-up IDs:
User visual sign-off required? Evidence supplied?
Commit SHA:
```

A response claiming “updated UI, all tests pass” with none of the above is **not acceptable**. Each task should end in a small, independently reviewable commit after tests, not a hundred-file cosmetic sweep.

## Acceptance matrix — exact user-visible outcomes

| Scenario | Compact | Detailed / Inspect | Invariant |
|---|---|---|---|
| Many reads/searches | Readable compact count, one current call | Individually inspectable calls and results | All operations retained, no count flicker |
| One edit | Path, grounded `+N −M`, short correct diff | Full bounded syntax/line-number diff, inspect raw | No fabricated line numbers; full-row background |
| Many edits | Aggregate changed-file summary, chosen preview | Ordered per-edit operations and source evidence | No full-history wall of green/red blocks |
| Failed tool | Name + actionable error visible | Inputs, failure reason, timings, copy | Failure never hidden inside successful group |
| Running shell | Command, state, bounded newest output, elapsed | Larger output/exit and full retained inspection | No fake exit status, no ANSI control injection |
| Completed shell | Quiet result + success/fail status | Expanded output/error if requested | Runtime/full-source truncation distinguished |
| Nested execute with 100 calls | Aggregate counts and one live child | Paged exact children with failure priority | Bounded aggregate physical rows |
| Delegated agent | Real child status/progress | Navigable child ID, result and job details | No wrong-parent or cross-server association |
| Running turn | Orbital throbber, stable activity label/time | Same logical marker beside detailed work | No spinner in composer/notice strip |
| Finished turn | Static completion/interruption/fail | Same completion evidence | No ticking historical animation |
| Context nearing limit | Accurate context token/percentage and warning | Detailed usage breakdown | No cumulative/session-token conflation |
| Unknown cost/context | `—` or actual tokens without percent | Explicit unavailable/stale state | Never coerced to zero |
| Queue while busy | One compact FIFO preview, stable editor | `/queue` inspect/cancel/steer | Server admission authoritative |
| Ctrl+O while scrolled up | Same content stays at same approximate screen row | Detailed tools become individually usable | Draft and source anchor unchanged |
| Overview with 2,000 sessions | Responsive groups and correct filters | Stable focus, paging and creation route | No viewport reset per background update |
| Permission/form | Clear action and safe choices | Full context, typed validation | Owner/epoch validation, no accidental allow |
| 40×12 terminal | Useful minimal content, no overflowing renderer | Bounded panels, no hidden action | Keyboard-only use remains possible |
| Reduced motion / `NO_COLOR` | Status words and symbols remain | Full inspection remains accessible | No invisible states or running timers |
| 10k–50k history | Responsive live-tail/reading | Bounded per-item paint and indexing | Work tracks visible content, not total history per tick |

### Stop/go failures that must block release

- Ctrl+O still shows only group summary plus child labels without actual tool results.
- A failed operation, edit, or short assistant message disappears during grouping.
- A long diff overtakes the full transcript or its background ends mid-cell/text instead of at the allocated row edge.
- Diff line numbers do not match source hunk semantics, or synthetic line numbers pretend to be actual file offsets.
- Footer lacks lifetime tokens, cost, or accurate context state **when server data is present**.
- A spinner/notice/queue update moves the composer or resets the reader's anchor.
- A running shell's output is not inspectable beyond the three-line tail when source permits fuller inspection.
- A stale response or user action targets a different server/session/child than the one selected when invoked.
- 40-column views overflow, hide required actions without fallback, or are unusable with keyboard only.
- `core` pulls a terminal/desktop widget library, or `margarita` pulls GPUI/Silvestris.
- Any one of Core/marg-rs/Sandcat is not rebuilt and tested after a shared change.

## Source index and design decisions

### Primary code references (frozen to inspected revisions)

**Original Margarita (TS):**

- [Transcript renderer and disclosure](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/ui/transcript-view.tsx) — `NodeView`, `ToolDisclosure`, `ToolView`, `ExecutionMarkerView`, `MarkdownBody`, cross-mode anchor.
- [Transcript grouping and live child summaries](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/domain/transcript.ts) — `foldAssistant`, `mergeAdjacentGroups`, `summarizeTools`, `liveToolLine`, previews and clipping.
- [Footer model](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/domain/footer.ts), [composer/footer view](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/ui/composer-view.tsx) and [footer specification](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/docs/13-usage-footer.md).
- [Throbber model](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/domain/throbber.ts), [animation view](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/ui/throbber-view.tsx) and [throbber specification](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/docs/21-throbber.md).
- [Diff construction](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/domain/edit-diff.ts), [diff browsing](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/ui/overlays.tsx), [overview layout](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/domain/overview-row-layout.ts) and [overview view](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/src/ui/overview-view.tsx).
- [Conversation spec](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/docs/05-conversation-rendering.md), [input map](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/docs/06-composer-and-keymap.md), [performance spec](https://github.com/estyseesghosts/margarita/blob/fe212134632c198b65c69b723a318c6e42823b9b/docs/27-performance.md).

**Sandcat and marg-rs (Rust):**

- [Shared transcript presentation](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/presentation/src/transcript.rs) — `build_rows_from`, `activity_burst`, `activity_box_row`, `shell_row`, `PresentationId`, `ListPlan`.
- [Tool classification and diff model](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/projection/src/tools.rs), [item IDs](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/projection/src/model.rs), [inspection](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/projection/src/inspection.rs).
- [Core usage selector](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/client-core/src/usage.rs) and [usage projection](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/projection/src/usage.rs) — actual server tokens/cost and latest-step context.
- [marg-rs transcript](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/margarita/src/transcript.rs), [draw/composer/footer](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/margarita/src/app/draw.rs), [app routing](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/margarita/src/app.rs), [Changes](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/margarita/src/changes.rs) and [overview](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/margarita/src/session_overview.rs).
- [Sandcat desktop's richer activity renderers](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/sandcat/apps/desktop/src/transcript_surface.rs) — useful as a real second consumer and behavioral cross-check, **not** as a pixel layout to transplant into Ratatui.
- [Runtime server snapshot](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/runtime/src/snapshot.rs), [shell watcher](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/runtime/src/supervisor/shells.rs), [diff ticket](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/client-core/src/diff_review.rs), [overview coordinator](https://github.com/estyseesghosts/sandcat/blob/1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f/core/crates/client-core/src/overview.rs).

### Attached UI-audit ZIP — adopt, adapt and **do not copy**

| Source document inside ZIP | Adopt/adapt into marg-rs | Explicitly do not replicate |
|---|---|---|
| **A01 `01-animations-spinner.md`** | One visible-only animation scheduler, static semantic state plus animated leaf, grapheme shimmer, fixed geometry | A 16 ms whole-window redraw, global never-evicted color cache, inconsistent reduced-motion behavior, gimmicky red-stall glow |
| **A02 `02-tool-rendering.md`** | Thin typed dispatcher, per-tool presenters, typed lifecycle, compact group and verbose child results, stable result gutter | String-sentinel error classification, unused hooks, a Rust clone of the React tool plugin system |
| **A03 `03-shell-rendering.md`** | Live five-line-style tail, final clipped preview, elapsed/exit metadata, background job detail, safe ANSI handling | Treating Bash/PowerShell the same when wire differs, untrusted final ANSI escape passthrough, hardcoding “3 lines forever” |
| **A04 `04-subagent-tasks-ui.md`** | Shared task status across inline tree, job details and footer summary, bounded child hierarchy, accurate owner | Five independent task caches, false nested hierarchy, status color inconsistencies |
| **A05 `05-diff-rendering.md`** | Semantic diff rows, real line-number gutter, full-row backgrounds, optional word emphasis, highlight cache, robust fallback and `/diff` browser | Two divergent word-diff engines, inconsistent line numbers, overflow when narrow, costly file reads to fabricate context |
| **A06 `06-prompt-input-ui.md`** | Stable prompt/composer geometry, in-cell caret, suggestions, attachment/queue strip, context-sensitive hints, fixed overflow behavior | 2,340-line prompt orchestrator, 5-row magic reservation, invisible Vim state, UTF-16 offset mistakes |
| **A07 `07-dialogs-design-system.md`** | Reusable dialog geometry, explicit modal context, validation, focus discipline, bounded list and key guide | Three unrelated overlay mechanisms, double framing, unregistered permissions, duplicate search dialogs |
| **A08 `08-messages-markdown.md`** | Per-message caching, stable measured heights, bounded viewport, reliable markdown and code formatting, copy raw source | First-500-char Markdown heuristic, divergent table renderers, hidden source-only search results |
| **A09 `09-other-ui-status-theming.md`** | Semantic theme tokens, one-line status, notice priority, terminal-aware fallbacks, no offscreen repaint | Full-color notice salad, globally shared timeout, unverified feature flag behavior, proprietary logos/skins |

### External API/engineering checks (not substitutes for the source trees)

- [Project Rust guide](https://github.com/estyseesghosts/style-guides/blob/master/rust-style-guide.md) and [Google Rust style guide](https://google.github.io/styleguide/rust/) — naming, small leaf modules, typed APIs, ownership, error reporting, testing, and readable hot-path code. The Google guide has Chromium-specific rules (for example on `async`); **do not** apply those special-scope rules as a blanket prohibition of the repository's Tokio runtime. Where repo conventions and Google guidance differ, document the local decision.
- [Ratatui 0.30.2 frame API](https://docs.rs/ratatui/0.30.2/ratatui/struct.Frame.html), [ListState](https://docs.rs/ratatui/0.30.2/ratatui/widgets/struct.ListState.html), and [rendering architecture](https://ratatui.rs/concepts/rendering/under-the-hood/) — verify actual behavior of `TestBackend`, list scroll offsets, mutable frame buffers, background cell styles and stateful drawing. **Do not** assume the audited Ink/React reconciliation model applies to Ratatui.
- [OpenCode v2 API documentation](https://opencode.ai/docs/api) and the checked-in `core/fixtures/` OpenAPI/contract snapshots — use only when a change hinges on live wire types or API versions. `opencode v2` in this plan never means v1; never import v1 command/status semantics as a shortcut.

### Final scope notes and limitations

This is an **implementation plan grounded in static source inspection, the attached ZIP and the provided screenshots**. The baseline source SHAs were retrieved from the connected repositories on 29 November 2026; neither client was built and run as part of authoring this document. Performance regressions, animation flicker and terminal-specific input problems therefore remain **hypotheses to verify** with Task 00 and subsequent TestBackend/real-terminal tests, not already measured facts.

This pass intentionally excludes a new network transport, a general-purpose terminal emulator for tool output, Vim/voice modes, full filesystem-based diff reconstruction, UI framework replacement, Sandcat desktop redesign, and speculative extra platform support. Those do not block the stated goal: a Ratatui Margarita with substantially better tool/diff/shell presentation and at least the original's information, interaction and reliability parity.

**Stop condition:** the current defect ledger has no outstanding P0/P1 interface or behavioral parity failures; every task's tests and source checks are green; screenshots demonstrate the intended restrained, professional layout at narrow and normal widths; and scrolling/input remain responsive under long sessions. Only then declare the migration complete.
