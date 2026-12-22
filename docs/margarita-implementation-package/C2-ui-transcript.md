# Workstream C2: the transcript

Runs after C1. May run beside C3: C2 owns `src/transcript.rs`,
`src/transcript/blocks.rs`, `src/transcript/markdown.rs`, `src/throbber.rs`,
`src/welcome.rs` and `src/diff_view.rs`; C3 owns the composer, footer, agent
list and overlays. If a C2 task needs a change in a C3-owned file, coordinate
first.

## Goal

Make the conversation read like the reference: grey user strips, `●` assistant
text, `● Name(args)` tool rows with short `⎿` result previews, dim summaries
with bold counts, full-width diffs, and a steady live-turn line, while keeping
Margarita's orbit throbber, cat, greetings and verbs.

## How the transcript is built (read this first)

- OpenClient's presentation layer turns the conversation into
  `PresentationRow`s (`presentation/src/transcript.rs:268-298`). Margarita's
  `TranscriptView` (`src/transcript.rs`) lays each row out into
  `LayoutLine`s and paints them.
- `row_lines` (`src/transcript.rs:957-1040`) picks the layout function by row
  kind: `blocks::shell` for shell entries, `blocks::routine` for tool
  activity, `content_lines` for prose and notices. Layouts are cached by row
  id, content revision, width, mode and child page, except for running rows
  and locally expanded rows.
- Each `LayoutLine` is one painted row: a list of styled spans, the byte
  offset it starts at (`start`, used by the reading anchor), and an optional
  click target (`hit`).
- `paint_line` (`src/transcript.rs:899-955`) paints a line and applies two
  things on top: the row style from `row_style` (`:1167-1202`), and the focus
  treatment, which replaces a leading `"   "` with `"▸  "` and appends
  `"  (Enter)"` (`:921-935`). **Any line that can be focused must still begin
  with exactly three spaces, in its first span.**
- `wrap_text` (`:1367`) wraps prose. It wraps at word boundaries only when the
  marker is exactly `"● "` (`:1391`). Change that condition, not the marker
  string, if another marker needs word wrapping.

Every task here must be checked in Compact and in Detailed (Ctrl+O) mode, at
40, 80 and 120 columns.

## Task list

| ID | Task | Needs |
| --- | --- | --- |
| C2-01 | User prompt strip | C1-01 |
| C2-02 | Assistant prose and Markdown details | C1-01 |
| C2-03 | Tool call rows: `● Name(args)` | C1-01 |
| C2-04 | Tool results: `⎿` gutter, 3-line previews, interrupted markers | A7 |
| C2-05 | Activity summaries with bold counts and live tense | — |
| C2-06 | Diffs: one painter, full-width rows, line numbers, word highlights | A6 |
| C2-07 | The live-turn line: keep the orbit, add tokens, stall fade, done line | A4, A5, B18 |
| C2-08 | The new-content pill | — |
| C2-09 | Running shells: live tails and shell entries | B14 |
| C2-10 | Subagent groups in the transcript | — |
| C2-11 | The session header | — |

---

## C2-01. User prompt strip

**Why.** The reference shows each user prompt as a full-width strip with a
subdued leading chevron, near-white text on a grey band. The chevron is `❯`
(U+276F): `docs/claudecode.md` prints it at line 62 (`❯ implement the next
task`, bytes `e2 9d af 20`), calls it a "subdued leading chevron" at line
131, and notes at line 158 that a wrapped prompt keeps the chevron only on
its first line. An earlier draft claimed the reference used `> ` and told
this task to swap the marker to `> `; that claim was wrong and is retracted
(owner ruling, 2026-12-19: the reference capture outranks the spec text).
Margarita uses `❯ ` (`content_lines`) on `#3a3a3a`.

**Instructions.**

1. Keep the user marker as `"❯ "` in `content_lines`, mirroring the reference
   chevron. Keep `"● "` for assistant text. (The earlier `"❯ "` -> `"> "`
   instruction is retracted; the capture shows `❯`.)
2. `row_style` already returns `USER_FG` on `USER_BG` for user rows (after C1-01
   renamed them). `paint_line` paints that style over the full row width
   because it renders a `Paragraph` with `.style(style)` into a rect of the
   full width. Keep that.
3. The blank separator line above each block stays unstyled
   (`paint_line`, `:937-944`). Do not change it.
4. Very long prompts: show at most the first 2,500 and the last 2,500
   characters, with one DIM line `… +N lines …` between them, when the prompt
   is longer than 10,000 characters (spec 01 §6.2). Apply this in
   `content_lines` only; copy (`selected_text`) reads painted cells, so copy
   of a cut prompt is cut too: note that in the PR.
5. The sticky prompt (`sticky_prompt`, `:863-878`) reads line index 1 as "the
   `❯` line". Update the comment; the logic is unchanged.

**Deliverables.** The change; tests: a user row's line 1 starts with `❯ `;
every cell of that row has `bg == theme::USER_BG`; the blank line above has
no background; a 20,000-character prompt paints the cut marker.

**Avoid.** Do not add padding rows inside the strip. Do not apply the
background to the blank separator.

**Regression traps.** The user prompt and the composer both use `❯`; this
task changes neither. Tests that pin the user strip's first line expect
`❯ `, not `> `. (Earlier drafts pointed at `src/transcript.rs`, `src/app.rs`,
`src/app/draw.rs` and `tests/corpus.rs`; the marker lives in
`crates/transcript`.)

**Verify.** Tests; dumps.

---

## C2-02. Assistant prose and Markdown details

**Why.** Small differences from spec 01 §7.2 that add noise: strikethrough is
on (`Options::ENABLE_STRIKETHROUGH`, `src/transcript/markdown.rs:72-75`),
which turns "~5 minutes" into struck text; links are blue and underlined
(`inline_style`, `:58-60`); inline code uses the code-block colour (`:165`,
`code_style` at `:67-69`); the horizontal rule uses `Color::DarkGray` (`:172`).

**Instructions.**

1. Remove `Options::ENABLE_STRIKETHROUGH`. Keep `ENABLE_TABLES`.
2. Links: `Style::new().fg(theme::SELECTION)`, no underline.
3. Inline code (`Event::Code` outside tables, `:165`): `fg(theme::PERMISSION)`.
   Fenced code keeps `theme::CODE`.
4. Headings: level 1 bold, italic and underlined; levels 2-6 bold. Today all
   headings are bold (`:53-55`); read the heading level from
   `Tag::Heading { level, .. }`.
5. Blockquote: `│ ` in `DIM`, text italic (keep the italic).
6. Horizontal rule: `───` in `DIM`.

**Deliverables.** The change; tests in `markdown.rs` for each rule above, and
a test that `~5 minutes` renders the tilde as text.

**Avoid.** Do not add syntax highlighting here (needs a new dependency; the
owner has not approved one). Do not add OSC 8 hyperlinks (Ratatui does not
emit them safely through its buffer).

**Regression traps.** Existing markdown tests that assert on underline or
strikethrough.

**Verify.** Tests.

---

## C2-03. Tool call rows: `● Name(args)`

**Why.** The reference row is `● ToolName(argument summary)`: bold name,
arguments in parentheses, a dot that blinks while running and turns green or
red when done (spec 01 §8.2). Margarita paints `● ` and the core's raw label
(`tool_block`, `src/transcript/blocks.rs:293-335`), not bold, and the dot is a
static `DIM` while running.

The core label is built as `"<Prefix> <subject>"` plus, for edits,
`"  <counts>"` (OpenClient `projection/src/tools.rs:291-331`). `Prefix` is
one of `Read`, `Search`, `Edit`, `Shell`, `Code`, `Fetch`, `Delegate`, or the
raw tool name for unknown tools; it never contains a space.

**Instructions.**

1. Add to `blocks.rs`:

   ```rust
   /// Splits a core tool label into (name, arguments, counts).
   /// "Shell cargo test" -> ("Shell", Some("cargo test"), None)
   /// "Edit src/a.rs  +3 -1" -> ("Edit", Some("src/a.rs"), Some("+3 -1"))
   /// "glob" -> ("glob", None, None)
   fn split_label(label: &str) -> (&str, Option<&str>, Option<&str>)
   ```

   Take the first line only. Name is up to the first space. Counts are a
   trailing `"  "` (two spaces) followed by text that starts with `+` or `-`.
   Unit-test it with every prefix and with odd input (empty, only spaces,
   unicode).
2. Keep today's special title for edits with a diff (`Write(path)` /
   `Update(path)`, `:300-318`), and use `split_label` for everything else.
3. Build the title line from spans:
   - `"● "`: colour by status: `SUCCESS` for completed, `ERROR` for failed,
     and for running/pending a blink between `DIM` and `TEXT`: phase
     `(now_ms / 600) % 2`. Use `crate::throbber::now_ms()`.
   - The name in `TEXT_STRONG`, bold.
   - If arguments: `"("`, the arguments in `TEXT`, `")"`. Truncate the
     arguments with `ui::truncate_end` so the whole line fits the width.
   - If counts: two spaces and the counts in `DIM`.
4. Running rows are already uncached (`row_lines`, `:980-984`), and
   `activity_redraw` (`src/app.rs:1281-1297`) redraws every 150 ms while the
   session is busy, so the blink needs no new timer. Do not blink when
   `reduced_motion` is set: use `DIM`.
5. In an expanded group (`group_block`, `:256-279`) the child disclosure rows
   (`▸ label · status`) become the same title line as step 3, prefixed with
   three spaces so focus still works: `"   ● Name(args)"`.

**Deliverables.** `split_label` with tests; the new title line; tests that
assert the spans (bold name, colours by status) at 80 columns and that
nothing overflows at 40.

**Avoid.**

- Do not print the raw tool name (`child.name`) instead of the prefix; the
  prefix is the readable name.
- Do not add a new animation clock; reuse the existing redraw.
- Do not change hit targets (`Hit::Tool(child.id)`).

**Regression traps.** `compact_folds_runs_like_the_reference_and_names_the_live_call`
and `detailed_lists_every_call_with_its_result` (`src/transcript.rs:1616`,
`:1684`) read the painted text. Update the expected strings to the new
format, keep every other assertion.

**Verify.** Tests; dumps at 80x24 with a running, a completed and a failed
call.

---

## C2-04. Tool results: `⎿` gutter, 3-line previews, interrupted markers

**Why.** The reference shows tool results behind a `  ⎿  ` gutter (two
spaces, `⎿`, two spaces) and previews 3 lines, then
`… +N lines (ctrl+o to expand)`; exactly one hidden line shows 4 lines with no
note (spec 01 §6.4, §9.2). Margarita uses `  └ `, previews 12 rows in Compact
(`COMPACT_OUTPUT_ROWS`, `blocks.rs:27`) and says
`… N more rows · inspect to read the rest` (`preview`, `:375-408`). Also, an
interrupted turn shows nothing in Compact (A7 fixes the data; this task
paints it).

**Instructions.**

1. Constants: `COMPACT_OUTPUT_ROWS = 3`; keep `DETAILED_OUTPUT_ROWS = 48` and
   `EXPANDED_ROWS = 100`.
2. Rewrite `preview` (`:375-408`):
   - First line gutter `"  ⎿  "`, later lines `"     "` (five spaces).
   - Hidden count `h = total - budget`. If `h == 1`, show one more line and
     no note. If `h > 1`, add a note line `"     … +{h} lines (ctrl+o to expand)"`
     in Compact, `"     … +{h} lines"` in Detailed.
   - Failures keep the *tail* (today's rule): the note goes **above** the
     shown lines and reads `"     … +{h} earlier lines"`.
3. The diff summary line (`diff_body`, `:431-443`) becomes
   `"  ⎿  Added N lines, removed M lines"` with the two numbers bold
   (separate spans).
4. The server-truncation warning (`tool_body`, `:361-371`) keeps its text,
   uses the `⎿` gutter and `WARNING`.
5. A run of calls is one entry, rewritten in place. While the agent works it
   shows the current call's description after the dot and, under it,
   `"  ⎿  $ command"`, wrapped to at most five lines. It stays up while the
   agent thinks. Once anything else follows, or the turn ends, it becomes the
   one-line summary. This replaces the earlier `"    └ $ command"` sub-row
   (user's reference recording, 2026-12-22). Edits, failures and delegations
   keep their own rows. Reasoning appears only in Detailed. Edits in a row,
   and one edit of several files, are one tree shaped like the agent tree:
   `● Edited 2 files`, then `├─ path · +1 −1` per change with its diff below.
6. Interrupted markers: after A9, a marker row arrives in Compact. In
   `content_lines`' notice branch (`src/transcript.rs:1123-1144`), paint marker
   rows as `"  ⎿  " + text` in `DIM` (or `ERROR` when failed).
7. Update the corpus case `interrupted-work` in `tests/fixtures/corpus.json`:
   its Compact expectation is "deliberately empty"; it must now contain the
   marker. Close the P2 row in `tests/fixtures/defects.md` with the test name.

**Deliverables.** The change; tests for 3 lines, 4 lines (one hidden, no
note), 8 lines (3 + note), a failure tail, and the corpus update.

**Avoid.** Do not apply the 3-line budget to shell entries (`blocks::shell`);
C2-09 handles those.

**Regression traps.** `detailed_shell_reads_canonical_body_and_reports_omitted_lines`
and `running_shells_show_status_gutter_and_truncation` cover shells; they must
not change in this task.

**Verify.** Tests; corpus test passes with the new expectation.

---

## C2-05. Activity summaries with bold counts and live tense

**Why.** The reference summarises a run of tool calls in one dim line with
bold counts, in the present tense while running (`Reading 3 files…`) and the
past tense when done (`Read 3 files`) (spec 01 §8.5-8.6). Margarita's
`summarize`/`phrase` (`blocks.rs:141-182`) produce one plain string in the
past tense and append `…` while running (`:219-224`).

**Instructions.**

1. Change `phrase` to return parts instead of a string:

   ```rust
   struct Phrase { verb: &'static str, count: usize, noun: &'static str }
   ```

   with two verb tables:

   | Category | Running | Done |
   | --- | --- | --- |
   | Read | Reading | Read |
   | Search | Searching for | Searched for |
   | Edit | Editing | Edited |
   | Shell | Running | Ran |
   | Code | Running | Ran |
   | Web | Fetching | Fetched |
   | Delegate | Delegating | Delegated |
   | Other | Calling | Called |

   Nouns and plurals stay as today.
2. A group is "running" when any child is running (today's rule, `:216-218`).
   Use the running verbs for **every** phrase in a running group, and add a
   single `…` at the end.
3. Build the line as spans: three leading spaces (required for focus, see
   "How the transcript is built"), then for each phrase: verb in `DIM`, a
   space, the count in `TEXT_STRONG` bold, a space, the noun in `DIM`;
   phrases joined by `", "` in `DIM`, later verbs lowercased as today.
4. Keep the counts from the reported children; never round or estimate.

**Deliverables.** The change; update
`adjacent_inspection_and_edit_runs_share_one_summary` (`blocks.rs`, test
module) to assert the text and that the count spans are bold; add a running
group test (`Running 2 shell commands, reading 1 file…`).

**Avoid.** Do not reorder phrases; first appearance order stays.

**Regression traps.** The focus treatment edits the first span's leading
three spaces (`src/transcript.rs:928-932`). Your first span must be exactly
`"   "` followed by the first verb, or a separate `"   "` span. Test focus on
a summary line.

**Verify.** Tests.

---

## C2-06. Diffs: one painter, full-width rows, line numbers, word highlights

**Why.** The reference paints diffs with full-width row backgrounds (dark teal
for additions, dark red for removals), a line-number gutter of
`digits + 3` cells, the `+`/`-` marker repeated on wrapped continuation lines,
and word-level highlights when less than 40% of a pair changed (spec 01
§10.1). Margarita colours only the text in previews and paints backgrounds
only when the user expands the call (`diff_body`, `blocks.rs:445-470`); it
has no numbers (A6 adds them), clips each line to one row (Task 09's rule),
and has two palettes (fixed by C1-01).

The owner has chosen the reference's wrapping over Task 09's clip-only rule.
Record that in `tests/fixtures/defects.md` (Notes section) when you change
the test that asserts clipping.

**Instructions.**

1. Move all diff row painting into `src/diff_view.rs`:

   ```rust
   pub(crate) struct DiffRow<'a> {
       pub kind: DiffLineKind,
       pub text: &'a str,          // without the leading +/-/space
       pub old_line: Option<u32>,
       pub new_line: Option<u32>,
       pub word_ranges: &'a [Range<usize>], // byte ranges to emphasise
   }
   /// Paints one diff row into one or more terminal rows of exactly `width` cells.
   pub(crate) fn paint(row: &DiffRow<'_>, gutter_digits: usize, width: usize) -> Vec<Line<'static>>;
   ```

2. Gutter: when the preview is numbered (`DiffPreview.numbered`, A6), the
   gutter is the line number right-aligned in `gutter_digits` cells, two
   spaces, the marker, one space. Use `new_line` for added and context rows,
   `old_line` for removed rows. When not numbered, the gutter is two spaces,
   the marker, one space. Markers: `+`, `-`, or a space for context.
3. Colours: added rows: whole row background `DIFF_ADDED_BG`, number and `+`
   in `DIFF_ADDED_MARK`, text in `TEXT`; removed rows: `DIFF_REMOVED_BG`,
   `DIFF_REMOVED_MARK`, text `TEXT`; context rows: no background, number
   `DIM`, text `TEXT`. Word ranges: background `DIFF_ADDED_WORD` /
   `DIFF_REMOVED_WORD`.
4. Wrapping: split the text by display cells at
   `width - gutter_width`. Every continuation row repeats the marker and
   leaves the number blank (spaces). Pad every row with spaces to exactly
   `width` cells so the background reaches the right edge.
5. Header lines: skip `---`/`+++`. Skip the first `@@`; paint later `@@`
   lines as a single `DIM` row `"   ..."` (omitted lines between hunks).
6. Word highlights: in `diff_body`, find runs of consecutive removed lines
   followed by an equal-length run of added lines. Pair them by index. For
   each pair, split both texts into words with
   `split_word_bound_indices`, compute the longest common subsequence of the
   words, and mark the words not in it. If the changed bytes are more than
   40% of the pair's combined length, mark nothing. Cap: skip pairs where
   either side has more than 200 words.
7. Budgets (`COMPACT_DIFF_ROWS` 16, `DETAILED_DIFF_ROWS` 64, `EXPANDED_ROWS`
   100) now count painted terminal rows, not diff lines. Stop adding rows at
   the budget and report the hidden count in diff lines as today.
8. Use the same painter in the Changes panel (`src/changes.rs:303`), which
   reads raw server patches: number those from their `@@` headers (they are
   real server patches).

**Deliverables.** The painter with unit tests (numbered and not, wrapping at
40 columns with repeated markers, padding to width, word ranges, the 0.4
rule, the 200-word cap); `diff_body` and `changes.rs` using it; the Task 09
test updated to assert wrapping, with the ledger note.

**Avoid.**

- Do not number unnumbered previews from 1. That is an invented figure.
- Do not syntax-highlight (needs a dependency the owner has not approved).
- Do not colour removed text red; the background carries the meaning.

**Regression traps.** The `large-diff` corpus case (`tests/fixtures/defects.md`,
closed) expects one bounded preview and a true "more edits" count; keep the
count logic. The anchor offsets (`LayoutLine.start`) must stay strictly
increasing across wrapped rows.

**Verify.** Tests; dumps at 40, 80 and 120 columns of a two-hunk edit.

---

## C2-07. The live-turn line: keep the orbit, add tokens, stall fade, done line

**Why.** Owner decision: keep the four-segment orbit throbber
(`ORBIT_FRAMES`, `src/throbber.rs:26`) and its 150 ms cadence. What changes is
everything around it:

- Tokens: the reference shows `(elapsed · ↓ N tokens)`. Margarita passes
  `output_tokens: None` always (`src/app/draw.rs:932-934`). A5 publishes
  `usage.current_turn`.
- Elapsed: timed from a local `Instant` (`activity_started`,
  `src/app.rs:804-819`); A4 publishes the server's `busy_ms`.
- Stall: the reference fades the spinner to red when nothing has arrived for
  3 s (spec 02 §2.4). Margarita has no stall signal.
- Done line: when the turn ends, the reference replaces the live line with a
  dim past-tense line. Margarita's model has `Phase::Completed`
  (`src/throbber.rs:36-44`, marked `#[allow(dead_code)]`) but never uses it;
  the slot vanishes (B18 only holds it through short gaps).
- Verbs are lowercase (`reading…`); the reference capitalises.

**Instructions.**

1. **Capitalise.** In `label_text` (`src/throbber.rs:224`), uppercase the
   first grapheme of the chosen wording. Leave the word lists unchanged.
2. **Tokens.** In `activity_facts` (`src/app/draw.rs:901-940`), set
   `output_tokens` from
   `active.usage.current_turn.map(|turn| turn.output_tokens.round() as u64)`.
   `None` stays `None`. `describe` already formats `↓ N tokens` with
   `compact_tokens` (`src/throbber.rs:181`).
3. **Elapsed.** On every `refresh`, store
   `server_clock = Some((snapshot.server_now_ms, Instant::now()))`. Compute
   the turn start in local epoch ms as
   `local_now_ms - (server_now_estimate - busy_ms)`, where
   `server_now_estimate = server_now_ms + elapsed_since_refresh`. Use it as
   `started_at_ms` when `busy_ms` is `Some`; otherwise keep today's local
   instant. Never show a negative elapsed time; clamp at 0.
4. **Stall.** Add `last_progress: Option<Instant>` to `App`. Set it to now in
   `refresh` whenever `changed` is true (`src/app.rs:728-737`) or the active
   conversation's usage changed, and when a turn starts. Add
   `stall: u64` (thousandths, 0..=1000) to `throbber::Facts`. In
   `activity_facts`: `since = last_progress.elapsed()`; if `since <= 3 s`,
   0; else `min(1000, (since - 3 s) * 1000 / 2 s)`. With reduced motion,
   jump to 1000 at 3 s. Smooth it: keep the previous painted value and move
   10% of the way to the target per frame.
5. **Paint the stall.** Generalise `blend_accent` (`src/transcript.rs:99-113`)
   to `blend(from: Color, to: Color, weight: u64) -> Color`. Glyph colour =
   `blend(shimmer colour, theme::ERROR, stall)`. Label: same blend applied to
   each grapheme's shimmer colour.
6. **Done line.** When the turn ends (B18's grace period expires), keep the
   slot and paint a completed line instead of nothing:
   - `Facts { phase: Phase::Completed, completed_label: Some(...) }` with the
     label `Done in {elapsed} · {clock}`, where `clock` is the local time
     formatted with the `time` crate as `[hour repr:12 padding:none]:[minute] [period]`
     (for example `2:40 PM`). If the turn was interrupted (the session's
     `last_execution` reports it), use `Interrupted after {elapsed}`; if it
     failed, `Failed after {elapsed}`.
   - `describe` already returns the `◌` glyph and a static row for
     non-running phases. Paint it in `DIM`.
   - Remove `#[allow(dead_code)]` from `Phase`.
   - The done line stays until the next prompt is submitted in this session
     or the user opens another session. When the next turn starts, the live
     line replaces it in the same slot, so nothing moves.
7. Keep `SPINNER_FRAME_MS` (150 ms, `src/app.rs:72`), `FRAME_INTERVAL_MS`,
   `ORBIT_FRAMES`, `ASCII_FRAMES`, the shimmer and the verb rotation exactly as
   they are.

**Deliverables.** The changes; tests in `throbber.rs` (capitalisation,
tokens present and absent, stall weights at 2 s, 4 s, 6 s, done label
formats); an app test that the slot's screen row is identical during the
turn, during a 2 s idle gap and after the turn ends.

**Avoid.**

- Do not replace the orbit glyphs or their timing. Not with `*`, `✻`, `✢`, `·`
  or any other symbol. This is an owner decision.
- Do not estimate tokens from text length.
- Do not use local time for elapsed when the server reported `busy_ms`.

**Regression traps.** `running_marker_has_a_state_verb_and_scrolls_away_with_history`
(`src/transcript.rs:1824`) and `the_throbber_holds_a_named_activity_through_short_gaps`
(`src/app.rs:5066`). The steadying rule (`steady_activity`,
`src/app.rs:907-929`) must still hold a named activity for 4 s.

**Verify.** Tests; a dump of a running line with tokens, a stalled line's
glyph colour, and a done line.

---

## C2-08. The new-content pill

**Why.** The reference shows a centred dark-grey pill on the bottom row while
the reader is scrolled up: `1 new message (ctrl+End) ↓`, or
`Jump to bottom (ctrl+End) ↓` when nothing new arrived (spec 01 §16).
Margarita paints `╶ ↓ N new ╴` in accent text, only when the row count grew
(`paint_new_pill`, `src/transcript.rs:663-691`), and it counts presentation
rows, which include tool activity.

**Instructions.**

1. Count messages, not rows: rows of kind `PresentationKind::Content` whose
   source item is `AssistantText` or `UserText`, added since the reader left
   the tail. Track the count of such rows at the moment `follow_tail` became
   false (replace `rows_when_left`).
2. Text: `" {n} new message{s} (ctrl+End) ↓ "` when `n > 0`, otherwise
   `" Jump to bottom (ctrl+End) ↓ "` (note the leading and trailing space).
3. Show it whenever `follow_tail` is false, not only when something is new.
4. Style: `fg(PILL_FG).bg(PILL_BG)`. Centre it on the transcript rect's
   bottom row; paint `Clear` under it first (as today).
5. Keep `pill_at` and the click-to-jump behaviour.

**Deliverables.** The change; tests: scrolled up with nothing new shows
"Jump to bottom"; two new assistant messages show "2 new messages"; new tool
rows alone do not count; following the tail shows no pill.

**Avoid.** Do not move the pill above the composer; it lives inside the
transcript rect.

**Regression traps.** `the_header_sits_above_the_first_row_and_new_rows_show_a_pill`
(`src/transcript.rs:2012`) asserts the old text; update it.

**Verify.** Tests.

---

## C2-09. Running shells: live tails and shell entries

**Why.** Two kinds of shells appear in the transcript, and neither looks like
the reference:

- **Tool-call shells** (the agent runs a command as a tool). These are
  `ToolChild`s of category `Shell`. While running, Margarita shows only the
  command (`"    └ $ command"`, `blocks.rs:232-243`); output appears only after
  the user opens the call. The reference shows, after 2 s, a tail box of at
  most 5 lines and a status row `+N lines` (or `~N lines` when only part of
  the output is known), elapsed time and size (spec 01 §9.1). The running
  body is already available: OpenClient puts the tool's live `output`
  metadata into `ToolChild.body` while running
  (`projection/src/tools.rs:333-356`).
- **Shell entries** (`PresentationKind::Shell`, OpenClient
  `ItemKind::Shell`: server-owned shells such as `!` commands). Margarita
  paints `! command` and a status line (`blocks::shell`, `blocks.rs:500-610`).
  The reference shows `!` in pink with the command on a tinted background
  (spec 01 §9.3).

**Instructions.**

1. Add to `TranscriptView` a map `running_seen: HashMap<TranscriptItemId, Instant>`:
   the first time a child is seen `Running`, record now; remove it when it is
   no longer running or no longer present. This is the observed start time;
   `ToolChild` has no server start time.
2. Pass the map (or a lookup closure) into `blocks::Context`.
3. For a **running** tool-call shell (in a group's live sub-row, or a
   standalone tool row), if it has been running at least 2 s, add under the
   `└ $ command` line:
   - Up to 5 lines: the last 5 non-empty lines of `child.body` (control
     characters are already stripped by `sanitize`), each prefixed with
     `"      "` (six spaces), in `DIM`, clipped to the width.
   - A status row: `"      +{n} lines · {elapsed}"` in `DIM`, or
     `"~{n} lines"` when `child.truncated` is true. When the body is empty:
     `"      Running… {elapsed}"`.
   - After the 2 s threshold, the hint `"      (ctrl+b to run in background)"`
     in `DIM` (B14 added Ctrl+B). This replaces the old
     `"Shift+F12 to move to background"` line and the 10 s threshold
     (`BACKGROUND_HINT_AFTER`, `src/transcript.rs:91`).
4. For a **finished** standalone tool-call shell, the C2-04 preview rules
   apply (3 lines and the hint). Folded groups keep only their summary.
5. For **shell entries** (`blocks::shell`):
   - Title line: `"!"` in `SHELL`, a space, then the command in `TEXT` on
     `SHELL_BG`, with one space of padding after it. Do not fill the row.
   - Status line: `"  ⎿  "` gutter instead of `"  └ "`; text unchanged.
     When the shell's retained size is known (`ShellOutputView.size`,
     OpenClient `runtime/src/snapshot.rs:565-566`; `TranscriptView::apply`
     receives `shell_outputs`), append `" · {size}"` formatted as `B`, `KB`,
     `MB` with one decimal.
   - Output budgets stay (`COMPACT_SHELL_ROWS` 20, `DETAILED_SHELL_ROWS` 60).
   - The background hint uses the C2-09 step 3 text and threshold.
6. Running rows are not cached, and `activity_redraw` repaints every 150 ms
   while busy, so elapsed times update without new timers.

**Deliverables.** The change; tests: a running shell child with 12 output
lines shows the last 5, the status row and the hint after 2 s; before 2 s
it shows only the command line; a shell entry's title has the `SHELL` and
`SHELL_BG` styles; size formatting.

**Avoid.**

- Do not show the tail for non-shell tools.
- Do not claim an exact line count when `truncated` is true; use `~`.
- Do not store tails per frame; compute from `child.body`.

**Regression traps.** `running_shells_show_status_gutter_and_truncation`,
`background_hint_waits_for_a_long_running_shell` (`src/transcript.rs:2121`)
and `shells_follow_the_reference_layout` (`:1705`) assert today's text; update
them to the new text and threshold, keep their structure.

**Verify.** Tests; dumps.

---

## C2-10. Subagent groups in the transcript

**Why.** Delegate calls are never folded (`is_foldable`, `blocks.rs:134-139`)
and each paints as a single `● <label>` row. The reference groups parallel
agent launches under one header with a tree of agents (spec 01 §11.3, the
"inline agent tree"). Live per-agent activity belongs to the agent list below
the prompt (C3-04); the transcript shows structure and outcome.

**Instructions.**

1. In `fold` (`blocks.rs:83-109`), in Compact mode only, collect consecutive
   children of category `Delegate` into a new node `Node::Agents(Vec<&ToolChild>)`.
   A single delegate stays `Node::Tool` (painted by C2-03 as
   `● Delegate(subject)`).
2. Paint `Node::Agents` as:

   ```text
   ● Running 3 agents…
        ├─ <subject>   running
        ├─ <subject>   done
        └─ <subject>   failed
   ```

   - Header: blank line first (as every block), then `● ` coloured by the
     group (blinking while any runs, `SUCCESS` when all done, `ERROR` if any
     failed), then `Running N agents…` while any runs, else
     `N agents finished`, plus `" · M failed"` when `M > 0`. Bold, `TEXT_STRONG`.
   - Rows: `"     ├─ "` or `"     └─ "` for the last, in `DIM`; the subject
     from `split_label` in `TEXT`, truncated; three spaces; the status word
     in `DIM` (`ERROR` for failed).
   - Hit target on the header: `Hit::Group(first.id)`, so Enter or click
     expands it into individual tool rows (reuse `context.groups`).
3. In Detailed mode, keep listing every call individually (today's rule).
4. For a single completed delegate, add the result line
   `"  ⎿  Done"` in `DIM` under its title.

**Deliverables.** The node, the painter, tests for 1, 3 and 3-with-a-failure
agents, expansion on Enter.

**Avoid.** Do not show per-agent token or tool counts here; the transcript
cannot match a `ToolChild` to a child session reliably. Do not nest deeper
than one level.

**Regression traps.** `is_foldable` keeps returning false for delegates;
`Node::Agents` is built before the foldable check, so delegates never enter
a read/search group.

**Verify.** Tests; dump.

---

## C2-11. The session header

**Why.** The reference header is the mascot, then the product name and
version in bold, a dim model line and a dim working directory, painted once
(spec 01 §5). Margarita's header (`welcome::lines`, `src/welcome.rs:101-143`)
has the cat, a bold greeting, detail, directory and a dim version, plus a
third column of key hints on wide terminals (`HINTS`, `:16-20`). It is rebuilt
on every frame (`welcome_lines`, called from `render_conversation`,
`src/app/draw.rs:789`).

Owner decision: keep the cat and the greetings.

**Instructions.**

1. New row layout (cat in `ACCENT`, column of 7 cells, two spaces):

   ```text
            <greeting>                     bold TEXT_STRONG
    /\_/\   margarita vX.Y.Z               bold TEXT_STRONG
   ( o.o )  <agent · provider/model#variant>   DIM
    > ^ <   <directory>                    DIM
   (blank)
   ```

2. Remove the hint column (`HINTS`, `HINT_WIDTH`, the `wide` branch). Those
   keys are in help (B17).
3. Truncate the detail and directory lines to the width with
   `ui::truncate_end` and `ui::truncate_start` respectively (the directory
   keeps its end).
4. Cache: store the last `(greeting, detail, directory, width)` and the lines
   in `App`; rebuild only when one of them changes.

**Deliverables.** The change; update `header_follows_the_reference_layout`
(`src/welcome.rs:149`) to the new rows; a test that rendering two frames with
the same inputs does not rebuild (count rebuilds in a `#[cfg(test)]` counter
like `RuntimeCounters`, `src/app.rs:264`).

**Avoid.** Do not change the cat or the greeting pools. Do not show the
header more than once per session.

**Regression traps.** `conversation_places_welcome_and_prompt_in_the_reference_regions`
(`src/app/draw.rs:1408`) and the overview's fresh-session header
(`render_overview`, `:290-299`).

**Verify.** Tests; dumps at 40 and 120 columns.
