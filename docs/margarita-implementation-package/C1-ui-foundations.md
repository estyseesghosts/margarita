# Workstream C1: UI foundations

Runs in phase 2, after workstream B is merged and Margarita pins the OpenClient
revision from A9. C2 and C3 build on everything here, so C1 lands first.

## Goal

Give Margarita the parts every later UI task needs: one place for colours,
a few drawing primitives, a fixed screen layout, and one bottom overlay slot
that every menu and dialog uses. After C1, Margarita should look almost the
same as before except that menus and dialogs open at the bottom and push the
transcript up, the way the reference does.

## Read this before you start

You are going to change layout code. Layout bugs in a terminal UI are
invisible in unit tests unless you assert on the painted buffer. For every
task in this document:

1. Write the `TestBackend` assertions first, at 80x24 and 40x12 at least.
2. Assert positions by row number and by the text on that row, not only by
   "contains".
3. Assert that nothing paints outside its rectangle: check the row above and
   the row below your area are unchanged.
4. Paste the 80x24 and 120x35 buffer dumps into the PR description for the
   owner (README, "UI changes need the owner's sign-off").

Ratatui basics you will use, so there is no guessing:

- `Layout::vertical([...]).areas(rect)` splits a `Rect` top to bottom.
  `Constraint::Length(n)` is exactly `n` rows (or fewer if there is not
  room); `Constraint::Min(n)` takes what is left, at least `n`.
- A `Rect` is `x, y, width, height` in cells. Row `y` is the top row of the
  rect; the last row is `y + height - 1`.
- `frame.render_widget(widget, rect)` paints only inside `rect`. Text longer
  than the width is cut off at the right edge; it never wraps unless you
  use `Paragraph::wrap`, which this code base does not.
- `ratatui::widgets::Clear` blanks a rect. Paint it before drawing over
  something else.

## Task list

| ID | Task |
| --- | --- |
| C1-00 | Record the new visual reference in the repository's plan |
| C1-01 | One theme module, and no colour literals anywhere else |
| C1-02 | Downsample colours on terminals without truecolour |
| C1-03 | Shared drawing primitives |
| C1-04 | One pure function for the conversation screen layout |
| C1-05 | The bottom overlay slot |
| C1-06 | Move every menu and dialog onto the overlay slot |

---

## C1-00. Record the new visual reference in the repository's plan

**Why.** `docs/marg-rs-ui-migration-plan.md` names the TypeScript client as
the reference (line 5) and its contract item 6 says to "Retain Margarita's own
identity, orbital throbber and restrained styling". Agents working in this
repository follow that plan (`CLAUDE.md`: agents never invent UI), so it must
say what the owner decided before any restyle lands.

**Instructions.**

1. In `docs/marg-rs-ui-migration-plan.md`, replace contract item 6 with:

   > 6. **Visual reference.** The visual reference is the TUI interface report
   > (`01-ui-recreation-spec.md`, `02-ui-behaviour-and-interactions.md`),
   > with these owner decisions applied: keep the four-segment orbit throbber
   > (`◜ ◝ ◞ ◟`); no `▶▶` glyph in the footer; keep model and cost in the
   > footer; keep the ASCII cat, the greetings and the verb list; supported
   > platforms are Windows and Linux. Borrow layout, spacing, row glyphs and
   > colour roles. Never copy another product's mascot, name, wording or
   > brand colour values.

2. Add the report's two files to `docs/reference/` if the owner agrees to
   keep them in the repository; otherwise reference them by name only.
3. Add a line under README "Documents" pointing to this package's location.

**Deliverables.** The doc change, nothing else.

**Avoid.** Do not edit other contract items.

**Regression traps.** None.

**Verify.** Owner review of the wording.

---

## C1-01. One theme module, and no colour literals anywhere else

**Why.** `src/theme.rs` holds 12 colours. About 120 more are hard-coded in 14
files: `session_overview.rs` (23), `jobs.rs` (17), `transcript.rs` (15),
`question.rs` (12), `app/draw.rs` (11), `changes.rs` (9), `rewind.rs`,
`diff_view.rs`, `catalog.rs` (6 each), `history.rs` (5), `plan.rs` (4),
`transcript/markdown.rs` (3), `review.rs` (2), `app/queue.rs` (1). Several are
named ANSI colours (`Color::Cyan`, `Color::Yellow`, `Color::DarkGray`), whose
look depends on the user's terminal palette. There are two different diff
palettes: `theme::ADDED_BG`/`REMOVED_BG` and `diff_view::style`
(`src/diff_view.rs:16-23`). Task 20 of the existing plan ("central terminal
theme tokens") was never started.

**Instructions.**

1. Rewrite `src/theme.rs` as a list of **roles**. Each role is a
   `pub(crate) const NAME: Color = Color::Rgb(r, g, b);` with a one-line doc
   comment saying where it is used. Use exactly these roles and values:

   | Role | Value | Used for |
   | --- | --- | --- |
   | `TEXT` | `#e6e6e6` | body text |
   | `TEXT_STRONG` | `#ffffff` | bold names, titles |
   | `DIM` | `#8a8a8a` | secondary text, hints, summaries |
   | `SUBTLE` | `#595959` | rules, the composer's border |
   | `INVERSE_TEXT` | `#000000` | text on a light selection background |
   | `ACCENT` | `#e8a25a` | throbber glyph and verb, focus marker |
   | `ACCENT_LIGHT` | `#ffd3a8` | throbber shimmer peak |
   | `SELECTION` | `#87afff` | selected row text, matched text, links |
   | `PERMISSION` | `#a3acf0` | overlay rule, dialog titles, inline code |
   | `SUCCESS` | `#7fc77f` | completed tool dot, success text |
   | `ERROR` | `#ff6b6b` | failed tool dot, error text, stall target |
   | `WARNING` | `#e5c07b` | caution notes, "needs input" |
   | `GOAL` | `#5f9fef` | goal indicator |
   | `BACKGROUND_WORK` | `#56b6c2` | counts of running shells and agents |
   | `AGENT` | `#58aee3` | agent name in the footer |
   | `USER_FG` | `#ffffff` | user prompt text |
   | `USER_BG` | `#5a5a5a` | user prompt strip |
   | `SHELL` | `#f07aa8` | `!` marker of shell entries |
   | `SHELL_BG` | `#3b3552` | background of a `!` command echo |
   | `PILL_FG` | `#ffffff` | new-content pill text |
   | `PILL_BG` | `#3a3a3a` | new-content pill background |
   | `DIFF_ADDED_BG` | `#073044` | added diff row |
   | `DIFF_REMOVED_BG` | `#5a0a0a` | removed diff row |
   | `DIFF_ADDED_WORD` | `#0e5a80` | changed words in an added row |
   | `DIFF_REMOVED_WORD` | `#8c1a1a` | changed words in a removed row |
   | `DIFF_ADDED_MARK` | `#56b6c2` | `+` marker and its line number |
   | `DIFF_REMOVED_MARK` | `#f07aa8` | `-` marker and its line number |
   | `CODE` | `#ffd3a8` | fenced code text |

   The spec measured the user strip at about `#7a7a7a`; `#5a5a5a` is used so
   white text stays readable. Show the owner both in the PR and let them pick.
2. Replace every colour literal in `src/` (outside `#[cfg(test)]` code) with a
   role. Use this mapping for the existing ones; when unsure, pick the role
   by what the colour *means*, not by how close the value is:

   | Today | Role |
   | --- | --- |
   | `theme::ACCENT` (pink), `transcript::ACCENT_LIGHT`, `draw.rs` `ACCENT` | `ACCENT`, `ACCENT_LIGHT` |
   | `Color::DarkGray`, `draw.rs` `MUTED`, `Color::Gray` | `DIM` |
   | `Color::Rgb(89, 89, 89)` in `prompt_box` | `SUBTLE` |
   | `Color::Cyan` for running work, `Color::LightCyan` | `BACKGROUND_WORK` (running) or `PERMISSION` (titles/borders) |
   | `Color::Yellow` for selection (`render_requests`) | `SELECTION` |
   | `Color::Yellow` for stale/warning | `WARNING` |
   | `Color::Green` | `SUCCESS` |
   | `Color::Red` | `ERROR` |
   | `Color::Blue`, `Color::Rgb(90, 169, 230)` (links) | `SELECTION` |
   | `Color::Rgb(88, 174, 227)` (footer agent) | `AGENT` |
   | `Color::White` | `TEXT_STRONG` |
   | `diff_view::style` colours, `ADDED_BG`, `REMOVED_BG` | `DIFF_*` roles |

3. Delete `diff_view::style`'s literals; make it return styles built from the
   `DIFF_*` roles. The transcript (`blocks.rs:455-458`) and the Changes panel
   (`changes.rs:303`) must both call it, so there is one diff palette.
4. Add a test file `tests/theme_literals.rs` that reads every `src/**/*.rs`
   file, strips `#[cfg(test)]` modules (stop scanning a file at a line equal
   to `#[cfg(test)]` followed by `mod tests`), and fails if it finds
   `Color::Rgb(`, `Color::Indexed(` or any named `Color::` variant other than
   `Color::Reset` outside `src/theme.rs`.

**Deliverables.** The new `theme.rs`, every replacement, the literal test.

**Avoid.**

- Do not change any layout, text or glyph in this task. Only colours.
- Do not use `Color::Reset` as a design colour; it is only for "no
  background".
- Do not add a runtime theme switcher. One dark palette is the scope.

**Regression traps.** Tests that assert colours, for example
`inline_diff_uses_full_width_add_remove_backgrounds`
(`src/transcript.rs:2326`) and `queued_preview_matches_the_reference_rows`
(`src/app/draw.rs:1348`), will fail. Update their expected colours to the
role constants (`theme::DIFF_ADDED_BG`), never to raw numbers.

**Verify.** The literal test passes. Buffer dumps at 80x24 before and after
show identical text.

---

## C1-02. Downsample colours on terminals without truecolour

**Why.** Every role is RGB. In a 256-colour terminal, and inside tmux without
`Tc`/`RGB`, the terminal approximates or drops RGB colours unpredictably.
The reference clamps to 256 colours inside tmux (spec 01 §3.1).

**Instructions.**

1. At startup, decide once whether to emit RGB:
   - RGB when `COLORTERM` is `truecolor` or `24bit`, or `WT_SESSION` is set
     (Windows Terminal), or `TERM_PROGRAM` is one of `WezTerm`, `iTerm.app`,
     `vscode`.
   - Otherwise 256 colours. Inside tmux (`TMUX` set) use 256 unless
     `MARGARITA_TRUECOLOR=1`.
   - `NO_COLOR` set to anything non-empty: no colours at all (map every
     colour to `Color::Reset`, keep modifiers).

   Store the decision in a `static COLOR_MODE: OnceLock<ColorMode>` in
   `theme.rs`.
2. In `draw` (`src/app.rs:601-624`), inside the `terminal.draw` closure, after
   `app.render(frame)` and the selection highlight, if the mode is not RGB,
   walk `frame.buffer_mut().content` and convert each cell's `fg`, `bg` and
   `underline_color` with `theme::downsample(color)`.
3. `downsample` maps `Color::Rgb` to the nearest xterm-256 index: try the
   6x6x6 cube (levels 0, 95, 135, 175, 215, 255) and the 24-step grey ramp
   (8 + 10*i), pick the closer by squared distance, and return
   `Color::Indexed(n)`. Leave other colours untouched.

**Deliverables.** The mode detection (as a pure function of an environment
map, so it is testable), `downsample` with tests for a few known colours
(`#000000` → 16, `#ffffff` → 231, `#808080` → 244), and the buffer pass.

**Avoid.** Do not convert in every widget; do it once per frame on the
buffer. Do not query the terminal with escape sequences at startup.

**Regression traps.** The selection read-back uses `last_frame`
(`src/app.rs:619-622`); converting colours does not change symbols, so copy
still works. Check that the conversion happens before `last_frame` is cloned
or after; either is fine, but be consistent.

**Verify.** Tests; by hand in tmux without `Tc`: colours look as intended.

---

## C1-03. Shared drawing primitives

**Why.** The same pieces are re-implemented in many files: three truncation
helpers (`transcript::clip`, `jobs::truncate`, `footer::truncate`), a
selected-row style per picker, hint lines joined by three spaces
(`src/app/draw.rs:178-220`). The reference has a small design system
(spec 01 §12.1). C1-05, C2 and C3 need these.

**Instructions.** Create `src/ui.rs` (add `mod ui;` to `main.rs`) with these
items. Each gets unit tests.

1. Text fitting. All widths are display cells (`unicode_width`), never bytes.

   ```rust
   /// Cuts to `cells`, ending with `…` when cut.
   pub fn truncate_end(text: &str, cells: usize) -> String;
   /// Keeps the end, starting with `…` when cut. For paths: the file name stays.
   pub fn truncate_start(text: &str, cells: usize) -> String;
   /// Keeps both ends with `…` in the middle.
   pub fn truncate_middle(text: &str, cells: usize) -> String;
   ```

   Replace `jobs::truncate` and `footer::truncate` with these. Leave
   `transcript::clip` in place until C2 (its callers are all in C2's files).
2. Rules:

   ```rust
   /// A full-width line of one repeated character.
   pub fn rule(width: u16, glyph: char, color: Color) -> Line<'static>;
   ```

3. Bylines (hint lines):

   ```rust
   /// Joins the non-empty parts with " · ", all in DIM.
   pub fn byline(parts: &[&str]) -> Line<'static>;
   ```

   Hint wording rule for every byline in the app: lowercase key name, then
   `to <verb>`: `↑/↓ to select`, `enter to confirm`, `esc to close`,
   `tab to switch`. Keys are written `ctrl+o`, `shift+tab` (no spaces around
   `+`).
4. List rows:

   ```rust
   pub struct Row<'a> { pub label: &'a str, pub detail: &'a str, pub selected: bool, pub enabled: bool }
   /// `❯ label   detail` when selected, `  label   detail` otherwise.
   /// The label column is `label_width` cells wide; the detail is DIM.
   /// Selected: label in SELECTION and bold. Disabled: everything DIM.
   pub fn list_row(row: &Row<'_>, label_width: usize, width: usize) -> Line<'static>;
   ```

5. A scrolling window that keeps the selection visible and centred where
   possible:

   ```rust
   /// First index to show so `selected` is centred in `rows`, clamped to the list.
   pub fn centred_window(selected: usize, len: usize, rows: usize) -> usize;
   ```

   When the list is clipped, callers paint `↑ N more` above and `↓ N more`
   below in DIM.
6. Key-value rows (for status and usage):

   ```rust
   /// Two columns: key in DIM padded to `key_width`, value in TEXT.
   pub fn key_value(key: &str, value: &str, key_width: usize) -> Line<'static>;
   ```

7. A ratchet: a height that never shrinks while something is visible.

   ```rust
   #[derive(Default)]
   pub struct Ratchet { max: u16 }
   impl Ratchet {
       /// Returns max(height, every height seen since the last reset).
       pub fn hold(&mut self, height: u16) -> u16;
       pub fn reset(&mut self);
   }
   ```

**Deliverables.** `src/ui.rs` with tests for every function, including wide
characters (CJK, emoji) and widths of 0, 1 and 2.

**Avoid.** No colour literals (C1-01). No layout decisions in these
functions; they draw lines, callers place them.

**Regression traps.** `footer::truncate` behaviour is asserted by footer tests
(`src/footer.rs:349-498`); the new function must give the same output where
those tests check it, or update the tests deliberately and say why.

**Verify.** Unit tests.

---

## C1-04. One pure function for the conversation screen layout

**Why.** `render_conversation` (`src/app/draw.rs:786-888`) computes its
layout inline, mixed with painting. `render_base` (`:63-222`) has a second
layout for other routes. Every C2/C3 task changes this layout, and without
one tested function each change risks the others.

**Instructions.**

1. In `src/app/layout.rs` (new), write:

   ```rust
   pub(super) struct ScreenFacts {
       pub composer_rows: u16,   // wrapped draft rows, at least 1
       pub queued_rows: u16,     // rows the queued preview wants
       pub notice_row: bool,     // reserve the notice row (B18 rule)
       pub agent_rows: u16,      // C3-04 agent list rows; 0 until then
       pub overlay_rows: Option<u16>, // Some(h) when an overlay is open (C1-05)
   }
   pub(super) struct ScreenAreas {
       pub transcript: Rect,
       pub notice: Rect,
       pub queued: Rect,
       pub composer: Rect,   // includes its two rules
       pub footer: Rect,
       pub agents: Rect,
       pub overlay: Rect,
   }
   pub(super) fn conversation_layout(area: Rect, facts: &ScreenFacts) -> ScreenAreas;
   ```

2. The rules, top to bottom, when no overlay is open:
   1. `transcript`: everything left, at least 2 rows.
   2. `notice`: 1 row if `notice_row`, else 0.
   3. `queued`: `min(queued_rows, area.height / 4)`, and 0 when
      `area.height <= 6` (today's rule, `src/app/draw.rs:807-811`).
   4. `composer`: `composer_rows + 2` (top and bottom rules), where
      `composer_rows` is capped at `max(3, area.height / 2 - 5)` (spec 01
      §13.1). For heights under 16 that formula is 3; that is intended.
   5. `footer`: 1 row.
   6. `agents`: `agent_rows`, but never more than `area.height / 4`.
   When an overlay is open: `transcript` gets the top, `overlay` gets
   `min(overlay_rows, area.height - 2)` rows at the bottom, and every other
   area is zero-sized (`Rect::default()` positioned at the overlay's top).
3. If the terminal is too small to give everything its rows, shrink in this
   order: `agents`, `queued`, `notice`, then `composer_rows` down to 1. The
   transcript keeps at least 2 rows and the footer keeps 1.
4. Rewrite `render_conversation` to call this function and paint into the
   returned rects. Do not change what is painted in each rect.

**Deliverables.** `layout.rs` with table-driven tests: for each of the six
matrix sizes, for overlay open and closed, for a 1-row and a 20-row draft,
assert every rect. Then the `render_conversation` rewrite with unchanged
buffer dumps (except where B18 and this task's composer cap change them;
list those differences in the PR).

**Avoid.** No painting in `layout.rs`. No `Frame` parameter. Pure in, pure
out.

**Regression traps.** `conversation_places_welcome_and_prompt_in_the_reference_regions`
(`src/app/draw.rs:1408`) and `baseline_captures_cover_the_target_size_matrix`
(`:1464`). The completion list paints upward over the transcript's last rows
(`:821-829`); keep computing its rect from `composer.y`.

**Verify.** Tests; dumps.

---

## C1-05. The bottom overlay slot

**Why.** The reference opens every menu and dialog in one place: a pane at the
bottom that replaces the prompt and footer and pushes the transcript up. The
pane is as tall as its content, at most the terminal height minus 2, so some
conversation always stays visible above it. A full-width `▔` rule in the
permission colour separates them (spec 01 §2.1, §12.1-12.2). Margarita has
three patterns instead and none of them push the transcript: full-screen
routes under a ` MARGARITA ` bar (`src/app/draw.rs:90-139`), centred bordered
popups (`render_usage` at `:554-610`, `catalog.rs:533-545`,
`history.rs:146-158`, also plan and rewind), and the jobs panel that replaces
the footer (`:65-87`).

**Instructions.**

1. Define in `src/app/overlay.rs`:

   ```rust
   /// What an open overlay needs from its content.
   pub(super) trait OverlayContent {
       /// Title shown in bold PERMISSION on the row under the rule.
       fn title(&self) -> String;
       /// Optional dim text after the title, separated by two spaces.
       fn subtitle(&self) -> Option<String> { None }
       /// Rows the body wants at this width, before clamping.
       fn body_rows(&self, width: u16) -> u16;
       /// Paints the body into `area` (already inset by 2 columns).
       fn render_body(&self, frame: &mut Frame<'_>, area: Rect);
       /// Hint parts for the bottom byline, e.g. ["↑/↓ to select", "enter to confirm", "esc to close"].
       fn hints(&self) -> Vec<String>;
   }
   ```

2. The overlay's total height is `1 (rule) + 1 (title) + 1 (blank) + body_rows + 1 (blank) + 1 (hints)`.
   Pass it to `conversation_layout` as `overlay_rows`; the layout clamps it to
   `area.height - 2`. If clamped, the body gets what is left and the content
   must scroll (each content type keeps its own scroll offset).
3. Paint the overlay rect like this, row by row (`o` is the overlay rect):
   - `o.y`: `ui::rule(o.width, '▔', theme::PERMISSION)`.
   - `o.y + 1`: two spaces, then the title in `PERMISSION` and bold, then
     two spaces and the subtitle in `DIM`.
   - `o.y + 2`: blank.
   - body: `Rect::new(o.x + 2, o.y + 3, o.width.saturating_sub(4), body_height)`.
   - one blank row.
   - last row (`o.y + o.height - 1`): two spaces, then `ui::byline(hints)`.
   Paint `Clear` over the whole overlay rect first.
4. Paint the transcript into the layout's `transcript` rect exactly as today.
   `TranscriptView::render_tail` anchors to the bottom of its rect, so the
   newest rows stay visible above the overlay without any extra code.
5. Input: while an overlay is open, keys go to the overlay's route handler
   (as now). Mouse: clicks and wheel inside the overlay rect go to the
   overlay (C3 adds row clicks); wheel over the transcript rect scrolls the
   transcript; clicks on the transcript are ignored. Replace the blanket
   `if self.overlay_base.is_some() { return; }` (`src/app.rs:996-1000`) with
   this rect test.
6. Keep `overlay_base` (`src/app.rs:97-111`) as the mechanism that restores
   the previous route on close.

**Deliverables.** `overlay.rs`, the layout integration, and one real content
type to prove it: move **Help** (`Route::Help`) onto it in this task (body =
B17's rows, two columns, scroll with ↑/↓). Tests at 80x24 and 40x12: rule on
the expected row, transcript's last line directly above the rule, hint line
on the last screen row, nothing painted below it.

**Avoid.**

- Do not draw a border box around the overlay. The rule above is the only
  separator.
- Do not keep the composer or footer visible under an overlay.
- Do not centre the overlay. It is always at the bottom, full width.

**Regression traps.** `catalog_popup_keeps_the_conversation_and_restores_it_on_escape`
(`src/app.rs:2316`) checks that the conversation is still painted behind a
popup and restored on Escape. Keep its intent: the transcript must still be
visible (now above, not behind) and Escape must restore the route.

**Verify.** Tests; dumps for the owner.

---

## C1-06. Move every menu and dialog onto the overlay slot

**Why.** Same as C1-05. Each route below must look and behave the same way.

**Instructions.** One commit per row of this table, in this order. For each:
implement `OverlayContent` for the route's state, delete its old painting
code (the full-screen branch in `render_base` or the centred popup), and keep
its key handling unchanged.

| Route | Today | Title | Body | Hints |
| --- | --- | --- | --- | --- |
| `Usage` | centred popup (`render_usage`) | `Usage` | `ui::key_value` rows, keys DIM | `esc to close` |
| `Status` | full screen | `Status` | `ui::key_value` rows; MCP lines as today | `↑/↓ to scroll · esc to close` |
| `Catalog` (model, agent, effort) | centred popup | `Select model` / `Select agent` | query line, then `ui::list_row`s in a `centred_window` | `↑/↓ to select · enter to apply · esc to cancel` |
| `History` | centred popup | `Prompt history` | query, rows | same as Catalog |
| `Plan` | centred popup | `Criteria and plan` | as today, in TEXT/DIM | `esc to close` |
| `Rewind` | centred popup | `Rewind` | as today | today's keys, byline form |
| `Review` | full screen | `Review changes` | list rows | today's keys, byline form |
| `Queue` | full screen | `Queued prompts` | list rows | today's keys, byline form |
| `Requests` | full screen | `Input requests` | list rows | `↑/↓ to select · enter to review · esc to close` |
| `Question` | full screen | the form's title | the form (question.rs render) | today's keys, byline form |
| `Permission` | full screen | see C3-08 | see C3-08 | see C3-08 |
| `Jobs` | full screen | see C3-07 | see C3-07 | see C3-07 |
| `Search`, `Export` | full screen | `Find in transcript` / `Export transcript` | one input line | `enter to find · esc to close` etc. |

After the last row, delete the ` MARGARITA ` title bar code
(`src/app/draw.rs:90-139`) and the per-route hint table (`:178-221`); every
route now supplies its own hints.

`Route::Overview` (the session list) is a full replacement screen in the
reference too (the "agents home"). It stays a full screen and is out of scope
here.

**Deliverables.** One commit per route, each with a 80x24 dump in the PR.

**Avoid.**

- Do not change what a route does, only where and how it is drawn.
- Do not leave two code paths for one route.
- Do not convert hint text to Title Case; follow C1-03's byline rule.

**Regression traps.** Each route has tests in `src/app.rs` that read rows by
number (`row_text`, `src/app.rs:2280`). Their row numbers will change. Update
the expected rows, keep the asserted text, and never weaken an assertion to
"contains anywhere".

**Verify.** All app tests pass; the owner reviews the dumps.
