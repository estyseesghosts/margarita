# Workstream C3: composer, footer, agent list, menus and dialogs

Runs after C1. May run beside C2. C3 owns `src/app/draw.rs` (except the
transcript calls), `src/footer.rs`, `src/goal.rs`, `src/completion.rs`,
`src/jobs.rs`, `src/catalog.rs`, `src/history.rs`, `src/question.rs`,
`src/requests.rs` rendering, and the overlay contents.

## Goal

Make everything around the transcript match the reference: a composer
between two rules with the session title on the top rule, a footer that leads
with the agent, a persistent agent list under the footer that you can click
to switch threads, and menus and dialogs that open in the bottom overlay
slot (C1-05).

Owner decisions that apply here: no `▶▶` glyph in the footer; keep model and
cost in the footer; tokens move to `/usage`.

## The target layout

With no overlay open, top to bottom (rows from C1-04's `conversation_layout`):

```text
 ... transcript ...
                                          ◎ goal · round 3     <- notice row: notice left, goal right
──────────────────────────────── margarita-redo ──   <- top rule, session title right
❯ fix the parser█                                    <- composer rows
──────────────────────────────────────────────────   <- bottom rule
 build · anthropic/opus · working · $1.24        esc to interrupt · 1 shell · ↓ to manage
 ● main                                              <- agent list (only while agents run)
 ○ general-purpose   Reading five files…        1m 44s · ↓ 110.5k tokens
```

With an overlay open, the composer, footer and agent list are hidden and the
overlay takes the bottom (C1-05).

## Task list

| ID | Task | Needs |
| --- | --- | --- |
| C3-01 | The composer | C1-04 |
| C3-02 | The footer | C1-03 |
| C3-03 | The notice row and goal indicator | B18, B20 |
| C3-04 | The agent list below the footer | A4, A8, C1-04 |
| C3-05 | The slash command menu | C1-03 |
| C3-06 | The @ mention menu | B16, C1-03 |
| C3-07 | Background work overlay (shells and agents) | C1-05 |
| C3-08 | Permission dialog overlay | B15, C1-05 |
| C3-09 | Help, status and usage overlays | B17, C1-06 |

---

## C3-01. The composer

**Why.** The reference composer is two horizontal rules with the input
between them, the session title cut into the right end of the top rule, a
`❯` indicator, and a viewport of `max(3, rows/2 - 5)` lines (spec 01 §2.3,
§13.1). Margarita draws the rules (`prompt_box`, `src/app/draw.rs:1110-1117`)
but no title; caps the viewport at a quarter of the height (`:802`); and
shows the placeholder `← overview` on an empty draft (`:867-873`). The draft
is painted as plain text, so a typed `/command` or `@mention` is not
highlighted (`:875-881`).

**Instructions.**

1. **Rules.** Paint both rules with `ui::rule(width, '─', theme::SUBTLE)`.
   Bash mode: when the draft starts with `!`, paint them in `theme::SHELL`.
2. **Title on the top rule.** After painting the top rule, if the session has
   a title (`session_summary().title`), paint
   `" " + ui::truncate_end(title, width / 2) + " "` in `DIM`, right-aligned so
   that it ends 2 cells before the right edge:
   `x = rect.x + rect.width - 2 - title_cells`. Skip it when the width is
   under 30.
3. **Indicator.** `❯` in `TEXT` bold, followed by a space, in the first two
   cells of the first input row (today's position). While a turn is running,
   paint it `DIM`. In bash mode, paint `!` in `SHELL` instead of `❯`.
4. **Viewport.** The composer row count comes from C1-04's cap. Inside it,
   keep today's "scroll so the caret row is visible" rule
   (`offset = cursor_row.saturating_sub(height - 1)`).
5. **Placeholder.** Empty draft and no queued prompts: paint nothing. Empty
   draft with queued prompts: `press ↑ to edit queued messages` in `DIM`
   (Up recalls the newest queued prompt, `src/app/input.rs:305-308`). Remove
   `← overview`.
6. **Highlights.** Extend `editor::ComposerLayout` (moved in B10) with, for
   each wrapped row, the byte offset where it starts. Then, when painting a
   row, split it into spans: a leading `/name` (only when `name` is a known
   local or catalog command) and every `@token` that
   `client_core::file_reference` recognises are painted in `SELECTION`; the
   rest in `TEXT`. The soft caret (inverted cell, `src/app.rs:610-614`) is
   applied after painting and is unaffected.

**Deliverables.** The change; tests at 80x24: the top rule ends with
`" <title> ──"`; a 10-line draft shows 7 input rows at 80x24 (the cap is
`max(3, 24/2 - 5) = 7`); the indicator cell is `❯` in bold; a `/model` draft paints `/model` in `SELECTION`; bash-mode rules are
`SHELL`.

**Avoid.** Do not draw side borders. Do not move the caret logic. Do not
highlight `/text` that is not a known command (it is sent as a prompt).

**Regression traps.** `a_wrapped_draft_uses_terminal_cell_widths`
(`src/app/draw.rs:1391`), `composer_lines` tests, and the overview's own
composer (`render_overview`, `:271-357`), which shares `prompt_box`; give it
the same rules and indicator, and keep its placeholder
(`working in <dir> · ← overview` on a fresh session) unless the owner asks
otherwise.

**Verify.** Tests; dumps.

---

## C3-02. The footer

**Why.** Owner decisions: the footer leads with the agent, as plain text, no
`▶▶`; model and cost stay; tokens move to `/usage`. From the reference: the
footer also carries contextual hints such as `esc to interrupt`, and counts
of background work with `↓ to manage` (spec 01 §13.5). Today's footer
(`footer_segments`, `src/footer.rs:140-255`, painted by `render_footer`,
`src/app/draw.rs:393-477`) has agent · model · state · tokens · cost, and
never shows hints or background counts. Running shells and agents are
invisible until you press ↓ or F12.

**Superseded (2026-12-19).** The owner later ruled that token spend stays in
the footer as width-tiered usage segments, and `/usage` keeps the full
breakdown. The "tokens move to `/usage`" decision above and instruction 1 are
kept as history; the footer now keeps a `tok` segment.

**Instructions.**

1. In `footer.rs`, remove the `Tokens` candidate (`:204-223`) and its
   `SegmentRole::Tokens`. Keep agent, model, state, cost, queue.
2. Add a right-hand side, computed after the left segments, from these facts
   (add them to `FooterFacts`):
   - `interruptible: bool`: a turn is running → `esc to interrupt`.
   - `shells: usize`, `agents: usize`: running jobs by kind (`JobsView::running`,
     `src/jobs.rs:223-229`, split by `kind == "shell"` and
     `kind == "subagent"`).
   Right-side text, joined by `" · "`:
   `esc to interrupt` (DIM), then the counts as `1 shell`, `2 shells`,
   `1 agent`, joined by `", "` (in `BACKGROUND_WORK`), then `↓ to manage`
   (DIM). Omit parts that do not apply.
3. Width rule: the left side keeps today's priority rules. The right side is
   painted only if it fits after the left side plus 3 cells of gap; when it
   does not, drop `↓ to manage` first, then `esc to interrupt`; keep the
   counts as long as possible.
4. Right-align the right side to the footer's last cell minus 1.
5. Click targets (`footer_hits`, `src/app/draw.rs:453-475`): the counts and
   `↓ to manage` open the background-work overlay (C3-07). Add
   `FooterAction::Jobs` and handle it in `footer_click`
   (`src/app/operations.rs:1439-1468`).
6. Colours: agent in `AGENT`; model, state and cost in `DIM`; state in
   `WARNING` when it is "needs input".

**Deliverables.** Updated `footer.rs` with tests: tokens never appear; at 120
columns all parts show; at 60 columns the hints drop before the counts; at 40
the right side is gone; a click on the counts opens the overlay.

**Avoid.** No `▶▶`, no mode word, no `(shift+tab to cycle)`. No token
counts.

**Regression traps.** `ordinary_width_shows_every_verified_figure`,
`narrow_widths_keep_state_and_queue_but_drop_detail`,
`mid_width_keeps_agent_and_money_but_shortens_the_model` and
`usage_segments_open_the_usage_popup_and_state_opens_status`
(`src/footer.rs:349-476`) assert tokens; update them to the new rule and say
so in the commit. `footer_stays_one_row_and_degrades_without_overflow`
(`src/app/draw.rs:1498`) must still pass at every width.

**Verify.** Tests; dumps at 40, 80, 120.

---

## C3-03. The notice row and goal indicator

**Why.** After B18 the notice row is reserved. The reference shows the active
goal as a blue indicator right-aligned above the top rule (spec 01 §11.5).
Margarita paints the goal badge in `DIM` (`render_notice`,
`src/app/draw.rs:1015-1021`).

**Instructions.**

1. Keep the badge text from `goal::badge` (`src/goal.rs:139-176`) and its
   glyphs. Paint it in `GOAL` (not `DIM`) when the goal is active; in `DIM`
   when paused, stale or unknown.
2. Notices on the left keep B20's tones: info `DIM`, error `ERROR`.
3. If notice and badge together are wider than the row, truncate the notice
   (`ui::truncate_end`), never the badge.
4. Remove the `Viewing <title> · esc return` notice (`:974-987`) **only when**
   the agent list (C3-04) is visible and marks the viewed thread. When the
   viewed child has finished and the list is hidden, keep the notice.

**Deliverables.** The change; tests for colours and truncation.

**Avoid.** Do not change the goal glyphs or wording.

**Regression traps.** Goal tests in `src/goal.rs` assert text only; keep them.

**Verify.** Tests.

---

## C3-04. The agent list below the footer

**Why.** In the reference, running subagents are listed below the footer:
`● main`, then one row per agent with its activity, elapsed time and tokens.
Clicking a row switches the transcript to that agent's thread; `main` switches
back. The list stays as long as agents run. Margarita's ↓ panel is in the
right place but appears only on demand (`src/app/input.rs:297-302`), replaces
the footer (`src/app/draw.rs:65-87`), mixes shells in, shows no `main` row, no
activity, elapsed time or tokens (`render_panel`, `src/jobs.rs:241-282`), and
cannot be clicked (`click`, `src/app.rs:1060-1094`, handles only footer
segments and transcript rows). Switching threads exists (`open_child`,
`return_to_parent`, `src/app.rs:1894-1931`) but only through Enter.

**Instructions.**

1. **Data.** Build `Vec<AgentRow>` each frame from:
   - The root session: the session you opened (if you are viewing a child,
     the root is `self.parent.session`).
   - Running jobs of the root with `kind == "subagent"` and a
     `child_session_id` (`JobsView::running`). Cap at 5 rows; if there are
     more, add one `DIM` row `  … N more` (not clickable).
   - For each child: its `SessionSummary` from `snapshot.sessions` (same
     server, `key.id == child_session_id`), giving `title`, `tokens.output`
     and (A4) `busy_ms`; and (A8) its `child_activity` entry giving the
     activity label.
   Turn the A8 watch on (`watch_children(root, true)`) while the list has at
   least one child, and off when it empties or the root changes.
2. **Visibility.** Show the list when at least one child row exists. Its
   height is `1 (main) + child rows (+1 overflow)`, passed to
   `conversation_layout` as `agent_rows`. It is hidden under an overlay.
3. **Rows.** Each row is one line, starting with one space:
   - Main: `● main` in `TEXT_STRONG` bold when the transcript shows the root;
     otherwise `○ main` in `DIM`.
   - Child: `●` bold when it is the viewed thread, else `○` in `DIM`; a space;
     the child title in `TEXT`, truncated to 24 cells and padded to 24; two
     spaces; the activity label in `DIM`, truncated to fit; then,
     right-aligned, `{elapsed} · ↓ {tokens} tokens` in `DIM`. Elapsed comes
     from `busy_ms` (C2-07's server clock rule); tokens use
     `throbber::compact_tokens`. Omit tokens when the summary reports 0 output
     tokens; omit elapsed when `busy_ms` is `None`.
   - Narrow widths: under 60 columns drop the activity, then under 45 drop
     the tokens.
4. **Mouse.** Record a hit rect per clickable row in `agent_hits:
   Vec<(Rect, AgentTarget)>` (like `footer_hits`). In `click`, test these
   before the transcript. `AgentTarget::Main` calls `return_to_parent`;
   `AgentTarget::Child(id)` opens that child. Refactor `open_child` into
   `open_child_session(&mut self, service, child_id: &str)` so it no longer
   depends on the jobs selection, and keep the old entry point calling it.
5. **Keyboard.** ↓ on an empty draft focuses the list (replacing today's
   jobs panel focus). While focused: ↑/↓ move, Enter opens, Esc unfocuses,
   `x` stops the selected child (`can_stop_child`, `src/jobs.rs:32-35`,
   through the existing stop path). The focused row is prefixed with `❯`
   instead of the leading space, in `SELECTION`.
6. **Waiting line.** When the root session is idle but children run, the
   live-turn slot (C2-07) shows `Waiting for N background agent(s) to finish`
   with the animated orbit glyph (it is real ongoing work). Add an optional
   `label_override: Option<String>` to `throbber::Facts`.
7. **Shells.** Shells are no longer listed here; the footer counts them and
   the background-work overlay lists them (C3-07). Delete `render_panel` and
   the footer-replacing branch in `render_base` once C3-07 lands.

**Deliverables.** The list, its layout integration, clicks, keys, the waiting
line, and tests: two running children render three rows; clicking the second
child row opens that child and the next frame marks it `●`; clicking `main`
returns; 40-column rows drop activity and tokens; the list disappears when
the children finish; under an overlay it is hidden.

**Avoid.**

- Do not show finished children.
- Do not show a zero token count as if measured; omit it.
- Do not open a child on mouse-down; open on mouse-up without a drag (the
  existing click rule, `src/app.rs:1011-1021`).

**Regression traps.**
`a_cross_host_child_is_refused_rather_than_opened_on_the_wrong_host`
(`src/app.rs:3637`) and
`the_inline_panel_lists_running_jobs_with_the_hint` (`src/jobs.rs:599`, to be
replaced). Session switching must keep each session's draft (B6).

**Verify.** Tests; a dump at 120x35 with two children.

---

## C3-05. The slash command menu

**Why.** The reference menu shows exactly 5 rows with the selection kept
centred, a light-blue selection, the typed text bold in both the name and the
description, and a name column that does not move while typing (spec 01
§13.6). Margarita matches by prefix only (`completion::items`,
`src/completion.rs:22-58`), shows 8 rows (`VISIBLE`, `:9`), scrolls the
selection to the bottom edge (`render_completion`,
`src/app/draw.rs:367-369`), paints the selected label in the accent
(`:371-375`), and closes the menu as soon as a space is typed (`:26-28`), so
there is no argument hint.

**Instructions.**

1. **Matching** (`completion::items`): case-insensitive. Rank: name starts
   with the query, then name contains it, then description contains it;
   within a rank, local commands before server commands, then by name.
   Record the matched byte range in the label and in the detail on each
   `Item` (`label_match`, `detail_match: Option<Range<usize>>`).
2. **Rows:** `VISIBLE = 5`. Use `ui::centred_window`. When clipped, the
   first row is `  ↑ N more` and the last `  ↓ N more` in `DIM` (they take
   rows from the 5).
3. **Columns:** label column width = the longest label among **all** current
   items (not just the visible ones) + 3, capped at 40% of the width, fixed
   until the query changes.
4. **Styles:** label `TEXT`, detail `DIM`; selected row: label `SELECTION`
   bold. Matched ranges bold in both columns. Paint with `ui::list_row`.
5. **Argument hint.** When the draft is exactly `/name ` (one trailing space)
   and `name` is a local command whose `arguments().hint()` is `Some`
   (`client_core::LocalCommand`, OpenClient `client-core/src/local_command.rs:74`),
   paint the hint in `DIM` right after the caret, inside the composer, and do
   not show the menu. Server commands have no hint field (`CommandInfo`,
   OpenClient `harness-api/src/models.rs:168-173`); show nothing for them.
6. Keep the menu's position: it opens upward over the transcript's last rows,
   directly above the composer's top rule (`src/app/draw.rs:821-829`).

**Deliverables.** The change; tests: `/sk` ranks names starting with `sk`
first; a description-only match appears after name matches; the selection
stays centred while moving through 12 items; the label column width does not
change while scrolling; `/model ` shows the hint and no menu.

**Avoid.** Do not fuzzy-match across non-contiguous letters in this task.
Do not move the menu below the composer.

**Regression traps.** `lists_local_then_server_commands_for_a_bare_prefix`
(`src/completion.rs:126`) asserts order; local-first within a rank keeps it
true for prefix queries. Tab/Enter acceptance and caret placement from B16.

**Capture check (2026-12-19).** `docs/claudecode.md` does not document the
slash menu, so it neither shows nor contradicts the `↑ N more` / `↓ N more`
clip rows; its only arrows are the jump-to-bottom affordance (line 78) and
`↓ to manage` (line 83). The markers above stand on the spec alone.

**Verify.** Tests; dump of `/s` at 80x24.

---

## C3-06. The @ mention menu

**Why.** The reference marks each suggestion's kind with a glyph (`+` file,
`◇` resource, `*` agent), truncates paths in the middle so the file name
stays, and caps the name column (spec 01 §13.6). Margarita shows the words
`Agent`, `File`, `Folder` in the detail column and lets long paths run off
the right edge (`mention_items`, `src/completion.rs:65-106`).

**Instructions.**

1. Label = glyph + space + name: `*` for agents, `+` for files, `+` for
   folders with a trailing `/` on the name. Detail column: empty (the glyph
   carries the kind).
2. Paths: `ui::truncate_middle(path, column_width - 2)`.
3. Use the same row painter, window and selection style as C3-05.
4. B16's `Searching files…` and failure rows stay, in `DIM`, not selectable.

**Deliverables.** The change; tests: a 120-character path keeps its file name
visible at 80 columns; agents show `*`; folders end in `/`.

**Avoid.** Do not change what is inserted on accept (`insert`, B16).

**Regression traps.**
`a_typed_reference_offers_agents_then_server_files` (`src/completion.rs:150`)
asserts labels; update the expected labels to the glyph form.

**Verify.** Tests.

---

## C3-07. Background work overlay (shells and agents)

**Why.** The reference opens a background-tasks overlay listing shells and
agents, with a detail view per task; a shell's detail shows the last 10 lines
in a 12-row box (spec 01 §11.3). Margarita's `Route::Jobs` is a full-screen
route (`src/app/draw.rs:151`, `JobsView::render`, `src/jobs.rs:171-216`)
with a separate list and detail pane, status glyphs `● ✓ ! – ?`
(`status_glyph`, `:507-515`) in named ANSI colours (`job_status_style`,
`:517-525`).

**Instructions.**

1. Implement `OverlayContent` for `JobsView`. Title `Background work`,
   subtitle `N running` in `DIM`.
2. Body has two modes:
   - **List**: one `ui::list_row` per job: label = glyph + space + title;
     detail = kind (`shell`, `agent`, `task`) and status word. Shells first,
     then agents, then others; running before finished within each.
   - **Detail** (Enter on a row): the title row, then `Command: …` or the
     description in `DIM`, then for shells the last 10 lines of output in a
     block of exactly 12 rows (pad with blank rows), for agents the child's
     summary (elapsed, tokens). Esc returns to the list.
3. Status glyphs and colours (one table in `jobs.rs`, replacing
   `status_glyph`/`job_status_style`):

   | Status | Glyph | Colour |
   | --- | --- | --- |
   | running | `▶` | `BACKGROUND_WORK` |
   | completed | `✓` | `SUCCESS` |
   | error | `✗` | `ERROR` |
   | cancelled | `✗` | `WARNING` |
   | unknown | `•` | `DIM` |

4. Keys (unchanged meaning): ↑/↓ select, Enter detail / open child, `x` stop
   or kill (as today: `can_stop_child`, `can_kill_shell`), PgUp/PgDn scroll
   output in detail, Esc back or close. Hints via byline:
   `↑/↓ to select · enter to open · x to stop · esc to close`.
5. Open it from F12, from `↓ to manage` in the footer (C3-02), and from the
   footer counts.

**Deliverables.** The overlay; tests for ordering, glyph table, the 12-row
shell box, and each key.

**Avoid.** Do not add a second way to kill shells. Do not poll the server
more often than `refresh_jobs` already does.

**Regression traps.**
`stale_jobs_are_labeled_and_retain_last_confirmed_rows`,
`selection_follows_job_identity_when_server_order_changes`,
`shell_tail_is_scoped_to_the_qualified_session` (`src/jobs.rs:684-715`) and
`a_failed_shell_stop_is_reported_not_claimed_as_killed` (`src/app.rs:2791`).
The freshness label (`freshness_label`, `:284-308`) moves to the subtitle;
keep its wording.

**Verify.** Tests; dumps.

---

## C3-08. Permission dialog overlay

**Why.** The reference shows a permission request at the bottom with the
conversation still visible above, a bold title in the permission colour, the
tool's own preview, a selectable option list, and a footer of keys (spec 01
§12.3). After B15, Margarita has the right options and scrolling, still in a
full-screen route with today's look.

**Instructions.**

1. Implement `OverlayContent` for the permission state from B15.
2. Title: `Permission request` in `PERMISSION` bold. Subtitle: the request's
   `action`, `ui::truncate_start` so its end stays visible, in `DIM`; for a
   child session's request, append ` · <child title>` (the reference's
   "@worker" suffix).
3. Body, top to bottom:
   - The message (if any) and resources, in `TEXT`, scrollable with
     PgUp/PgDn. If the request maps to a transcript tool call that has a diff
     preview, paint the diff with C2-06's painter instead of the resources
     list.
   - One blank row.
   - The options as a numbered list: `❯ 1. Yes` (selected, `SELECTION` bold),
     `  2. Yes, and don't ask again for: <patterns>`, `  3. No`. Options are
     always visible: give them their rows first, then the scrolled text gets
     what remains.
4. Hints: `↑/↓ to select · enter to confirm · pgup/pgdn to scroll · esc to dismiss`.
5. While a permission is pending for the open session and no overlay is
   open (for example the user is typing), say what waits in `WARNING` on the
   notice row (spec 01 §13.1), and keep today's `needs input · F4 review`
   footer state. The row reads `Waiting for your approval · shell · 4m`, or
   `your answer` for a question. The age appears after one minute. Several
   requests read `Waiting for you · 3 requests`. A request from another agent
   in the tree starts with `Another agent is waiting`.

**Deliverables.** The overlay; tests at 80x24 and 40x12: the rule, title,
options always visible, scroll works, the conversation's last line is
directly above the rule.

**Avoid.** Do not auto-select a reply. Do not send on a single key without
the user pressing it (B15's direct letter keys remain, they are explicit).

**Regression traps.** The B15 tests; `pending_permission_never_replaces_a_typed_draft`
(`src/app.rs:3115`): the overlay must not open over a non-empty draft
automatically (today's rule in `refresh`, `src/app.rs:782-799`).

**Verify.** Tests; dumps.

---

## C3-09. Help, status and usage overlays

**Why.** C1-05 moved Help onto the overlay and C1-06 moved Status and Usage.
This task makes their contents match the reference: help as three columns of
keys and commands (spec 01 §13.6), status and usage as aligned key/value
columns with dim keys (spec 01 §12.6).

**Instructions.**

1. **Help** body: three columns at widths 24, 35 and the rest, filled
   column-major from B17's rows (commands first, then keys). Keys are written
   in the byline style (`ctrl+o`, `shift+tab`). Below 80 columns, fall back to
   two columns (label, description). `?` toggles help from an empty draft
   (B14); Esc closes.
2. **Status** body: `ui::key_value` rows, key column = longest key + 2. Rows
   as today's content (`render_status`, `src/app/draw.rs:611-692`); the MCP
   server lines (`status_mcp_lines`, `:694-766`) under a `MCP servers` heading
   in `TEXT_STRONG` bold. Add a `Diagnostics` heading listing A2's
   diagnostics when present.
3. **Usage** body: `ui::key_value` rows from today's content
   (`render_usage`, `:554-610`): session cost, tokens (input, output,
   reasoning, cache read, cache write, each only when reported), usage
   windows. This is where tokens live now that the footer drops them.
   Unknown values are written `unknown`, never `0`
   (`usage::tests::unknown_values_are_never_shown_as_zero`).

**Deliverables.** The three bodies; tests: help at 120 columns has three
columns starting at cells 2, 26 and 61; status keys are `DIM`; usage shows
`unknown` for missing fields.

**Avoid.** Do not invent usage fields the snapshot does not have.

**Regression traps.** `usage_popup_reads_the_subscribed_detail_over_the_conversation`
(`src/app.rs:3737`) and `usage::tests::usage_windows_keep_unknown_fields_named`.

**Verify.** Tests; dumps.
